// SPDX-License-Identifier: AGPL-3.0-only
//! Private process transport. The journal-facing adapter owns the only
//! production call site. The request travels over stdin to the worker.
use crate::CLEANUP_UNCONFIRMED;
use crate::Kept;
use crate::catalog::{
    Access, Action, FOLDER_BUSY, FOLDER_FREE, WAITING, WORKER_HELLO, parse, time_limit,
};
use crate::idle::{self, Idle};
use crate::output::{FILE, MAX_BYTES};
use crate::tree;
use psys_outlets::media::LIMIT;
use psys_session_journal::tools::Output;
use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, PipeReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// How long a call may wait for another command in its folder. That command has
/// a time limit of its own, and the person can stop either of them.
const LONGEST_WAIT: Duration = Duration::from_secs(600);
/// What a flood of output keeps of its start, and as much of its end.
const KEPT_END: usize = MAX_BYTES / 2;
/// A cut moves to the next line end within this many bytes.
const LINE: usize = 4096;

pub(crate) struct Process {
    pub(super) child: Child,
    pub start: u64,
    pub nonce: String,
    request: Vec<u8>,
    output: PipeReader,
    bytes: Vec<u8>,
    /// The end of more shell output than `most`. `bytes` then holds the start.
    tail: VecDeque<u8>,
    /// Bytes taken from the pipe, including any dropped over the limit.
    taken: usize,
    metadata: Vec<u8>,
    /// A detached process may still hold the output pipe after the worker.
    may_outlive: bool,
    diagnosis: Option<String>,
    /// The most bytes that the worker may return, or that are kept of a shell.
    most: usize,
    /// A flood from a shell is shortened. Anything else over the limit stops.
    shell: bool,
    exceeded: bool,
    failed: bool,
    pub interrupted: bool,
    pub raw_len: usize,
    limit: Option<Duration>,
    deadline: Option<Instant>,
    /// Since when it waits for another command in the folder.
    waiting: Option<Instant>,
    longest_wait: Duration,
    /// The end of the output, shared with the host while the call runs.
    pub live: Output,
    /// Outlives its call, so only the end of its output is kept.
    pub background: bool,
    idle: Option<Idle>,
}

// Use the very process that will receive the request. A separate version
// probe would allow a replacement between the probe and launch.
fn check_worker(stderr: &mut std::process::ChildStderr) -> io::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut greeting = [0; WORKER_HELLO.len()];
    let mut filled = 0;
    while filled < greeting.len() && Instant::now() < deadline {
        match stderr.read(&mut greeting[filled..]) {
            Ok(0) => break,
            Ok(n) => {
                filled += n;
                if !WORKER_HELLO.starts_with(&greeting[..filled]) {
                    break;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(e) => return Err(e),
        }
    }
    if greeting != WORKER_HELLO {
        return Err(io::Error::other(concat!(
            "incompatible or missing psyche-worker version, expected ",
            env!("CARGO_PKG_VERSION")
        )));
    }
    Ok(())
}

/// How to start the worker.
pub struct Start<'a> {
    pub command: Command,
    /// Sets the job's own variables, once those of the host are gone.
    pub prepare: &'a dyn Fn(&mut Command),
}

impl Process {
    /// Change how long a command may show no sign of life.
    pub fn quiet_limit(&mut self, limit: Duration) {
        if let Some(idle) = &mut self.idle {
            idle.limit = limit;
        }
    }

    /// Change how long the call may wait for the folder.
    #[allow(dead_code)] // Only tests cannot wait as long as a host can.
    pub fn wait_limit(&mut self, limit: Duration) {
        self.longest_wait = limit;
    }

    /// Whether the output is a file. Only its worker says so, before the file.
    fn is_file(&self) -> bool {
        self.metadata == FILE.as_bytes()
    }

    /// The file that a finished worker returned.
    pub fn take_file(&mut self) -> Option<Vec<u8>> {
        (self.is_file() && !self.failed && !self.interrupted)
            .then(|| std::mem::take(&mut self.bytes))
    }

    fn raw(&self) -> String {
        if self.is_file() {
            // No part of it is text.
            String::new()
        } else if self.background {
            self.live.text(usize::MAX)
        } else if self.tail.is_empty() {
            String::from_utf8_lossy(&self.bytes).into_owned()
        } else {
            let (start, end) = self.ends();
            format!(
                "{}\n[psyche: {} bytes of output left out here]\n{}",
                String::from_utf8_lossy(start),
                self.taken - start.len() - end.len(),
                String::from_utf8_lossy(&end),
            )
        }
    }

    /// Both ends of a flood. They break between lines if the lines are short,
    /// and never inside a character.
    fn ends(&self) -> (&[u8], Vec<u8>) {
        let inside = |byte: &u8| byte & 0xc0 == 0x80;
        let start = &self.bytes[..];
        let near = &start[start.len().saturating_sub(LINE)..];
        let cut = match near.iter().rposition(|byte| *byte == b'\n') {
            Some(at) => start.len() - near.len() + at,
            // The last character may go on in what was left out.
            None => {
                let back = start.iter().rev().take(3).take_while(|b| inside(b)).count();
                let lead = start.len().saturating_sub(back + 1);
                match std::str::from_utf8(&start[lead..]) {
                    Ok(_) => start.len(),
                    Err(_) => lead,
                }
            }
        };
        let near = self.tail.iter().take(LINE);
        let skip = match near.clone().position(|byte| *byte == b'\n') {
            Some(at) => at + 1,
            None => near.take(3).take_while(|b| inside(b)).count(),
        };
        (&start[..cut], self.tail.range(skip..).copied().collect())
    }

    pub fn partial(&self) -> String {
        let raw = self.raw();
        match &self.diagnosis {
            Some(reason) => format!("[stopped: {reason}; effects may be partial]\n{raw}"),
            None => raw,
        }
    }

    /// `command` starts the worker. `prepare` gets the last word on its
    /// environment, after the host's own settings are gone.
    pub fn gated(
        start: Start<'_>,
        root: &Path,
        name: &str,
        args: &str,
        access: Access,
        search: &[(&str, &str)],
        kept: &Kept,
    ) -> io::Result<Self> {
        let Start {
            mut command,
            prepare,
        } = start;
        let mut random = [0; 16];
        File::open("/dev/urandom")?.read_exact(&mut random)?;
        let nonce = format!("{:032x}", u128::from_be_bytes(random));
        // A length-prefixed name leaves the exact argument bytes intact.
        // A zero-length frame is a refusal, never an executable request.
        let size = name.len().saturating_add(args.len());
        let mut request = Vec::new();
        let mut background = false;
        let mut idle = None;
        let limit = if size > MAX_BYTES {
            None
        } else {
            request.extend_from_slice(&(name.len() as u32).to_be_bytes());
            request.extend_from_slice(name.as_bytes());
            request.extend_from_slice(args.as_bytes());
            match parse(name, args) {
                Ok(Action::Shell {
                    timeout,
                    background: beside,
                    ..
                }) => {
                    background = beside;
                    // A server that waits for work is not stuck.
                    idle = (!beside).then(Idle::default);
                    time_limit(timeout, beside).map(Duration::from_secs)
                }
                _ => None,
            }
        };
        // Invalid in UTF-8, even when arguments contain embedded newlines.
        request.push(0xff);
        let (output, writer) = io::pipe()?;
        // SAFETY: this private read end remains open. The write end stays
        // blocking so a streaming shell never loses output on backpressure.
        if unsafe { libc::fcntl(output.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } < 0 {
            return Err(io::Error::last_os_error());
        }
        if access == Access::Confined || name != "shell" {
            command.env_clear();
        }
        // An older worker ignores a flag it does not know and stays bounded.
        match access {
            Access::Confined => drop(command.arg("--confined")),
            Access::Full => drop(command.arg("--unconfined")),
            Access::Session => {}
        }
        command
            .arg("--handshake")
            .args(kept.args())
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(writer)
            .stderr(Stdio::piped());
        // The host's own settings hold gateway keys and database addresses.
        for (name, _) in std::env::vars_os() {
            let bytes = name.as_encoded_bytes();
            let own: [&[u8]; 5] = [
                b"PSYCHE_",
                b"ICARUS_",
                b"RIYA_",
                b"STENCIL_",
                b"CORALBRICKS_",
            ];
            if own.iter().any(|prefix| bytes.starts_with(prefix)) {
                command.env_remove(name);
            }
        }
        prepare(&mut command);
        command.env("PSYCHE_LAUNCH", &nonce);
        // They can hold a key, which not even `web_fetch` may know.
        let told = search.iter().copied().filter(|(setting, _)| match name {
            "web_search" => true,
            "web_fetch" | "read" => *setting == crate::excerpt::LONG,
            _ => false,
        });
        command.envs(told);
        // SAFETY: setsid is async-signal-safe, and needs no shared state.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = command.spawn()?;
        let start = match tree::started(child.id()).and_then(|start| {
            let stderr = child.stderr.as_mut().ok_or(io::ErrorKind::BrokenPipe)?;
            // SAFETY: this is the parent's live, private metadata read end.
            if unsafe { libc::fcntl(stderr.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } < 0 {
                return Err(io::Error::last_os_error());
            }
            check_worker(stderr)?;
            Ok(start)
        }) {
            Ok(start) => start,
            Err(e) => {
                drop(child.stdin.take());
                let _ = child.kill();
                std::thread::spawn(move || child.wait());
                return Err(e);
            }
        };
        Ok(Self {
            child,
            start,
            nonce,
            request,
            output,
            bytes: Vec::new(),
            tail: VecDeque::new(),
            taken: 0,
            metadata: Vec::new(),
            may_outlive: access == Access::Full && name == "shell",
            diagnosis: None,
            // Only a file can be longer than any text, and a request holds no more.
            most: if name == "read" {
                usize::try_from(LIMIT).unwrap_or(usize::MAX)
            } else {
                MAX_BYTES
            },
            shell: name == "shell",
            exceeded: false,
            failed: false,
            interrupted: false,
            raw_len: 0,
            limit,
            deadline: None,
            waiting: None,
            longest_wait: LONGEST_WAIT,
            live: Output::default(),
            background,
            idle,
        })
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    pub fn failed(&self) -> bool {
        self.failed
    }

    pub fn release(&mut self) -> io::Result<()> {
        let mut gate = self.child.stdin.take().ok_or(io::ErrorKind::BrokenPipe)?;
        gate.write_all(&std::mem::take(&mut self.request))?;
        self.deadline = self.limit.map(|duration| Instant::now() + duration);
        self.live.start();
        Ok(())
    }

    fn drain(&mut self) -> io::Result<bool> {
        let mut chunk = [0; 16384];
        match self.output.read(&mut chunk) {
            Ok(0) => Ok(true),
            Ok(n) => {
                self.taken += n;
                self.live.push(&chunk[..n]);
                if self.background {
                    return Ok(false);
                }
                let keep = if self.tail.is_empty() {
                    n.min(self.most - self.bytes.len())
                } else {
                    0
                };
                self.bytes.extend_from_slice(&chunk[..keep]);
                if keep < n && self.shell {
                    // Closing the pipe would end the command half way.
                    if self.tail.is_empty() {
                        self.tail.extend(self.bytes.drain(KEPT_END..));
                    }
                    self.tail.extend(&chunk[keep..n]);
                    let excess = self.tail.len().saturating_sub(KEPT_END);
                    self.tail.drain(..excess);
                } else {
                    self.exceeded |= keep < n;
                }
                Ok(false)
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(2));
                Ok(false)
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Read what the pipe holds right now, without waiting for its end.
    fn drain_waiting(&mut self) -> io::Result<()> {
        let mut waiting: libc::c_int = 0;
        // SAFETY: the descriptor is open and FIONREAD writes one int.
        if unsafe { libc::ioctl(self.output.as_raw_fd(), libc::FIONREAD, &raw mut waiting) } < 0 {
            return Err(io::Error::last_os_error());
        }
        let goal = self.taken + usize::try_from(waiting).unwrap_or(0);
        while self.taken < goal && !self.exceeded {
            if self.drain()? {
                break;
            }
        }
        Ok(())
    }

    fn read_metadata(&mut self) -> io::Result<()> {
        let stderr = self
            .child
            .stderr
            .as_mut()
            .ok_or(io::ErrorKind::BrokenPipe)?;
        let mut chunk = [0; 4096];
        while self.metadata.len() < chunk.len() {
            match stderr.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => self
                    .metadata
                    .extend_from_slice(&chunk[..n.min(4096 - self.metadata.len())]),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        self.hear_folder();
        if self
            .metadata
            .windows(CLEANUP_UNCONFIRMED.len())
            .any(|line| line == CLEANUP_UNCONFIRMED.as_bytes())
        {
            self.diagnosis = Some("cleanup unconfirmed".into());
            // Collect output already in the pipe without waiting for EOF.
            while !self.exceeded {
                let before = self.taken;
                if self.drain()? || self.taken == before {
                    break;
                }
            }
            return Err(io::Error::other("worker cleanup unconfirmed"));
        }
        Ok(())
    }

    /// Take out what the worker says about the folder. It is not part of the
    /// result, and no time limit runs before the call starts.
    fn hear_folder(&mut self) {
        if self.metadata.starts_with(FOLDER_BUSY) {
            self.metadata.drain(..FOLDER_BUSY.len());
            self.waiting = Some(Instant::now());
            self.deadline = None;
            self.live.push(format!("{WAITING}\n").as_bytes());
        }
        if self.waiting.is_some() && self.metadata.starts_with(FOLDER_FREE) {
            self.metadata.drain(..FOLDER_FREE.len());
            self.waiting = None;
            self.deadline = self.limit.map(|duration| Instant::now() + duration);
            self.live.push(b"The folder is free\n");
        }
    }

    /// Wait on for the folder, or give up before the call has done anything.
    fn wait_for_folder(&mut self, since: Instant) -> io::Result<Option<String>> {
        if since.elapsed() < self.longest_wait {
            std::thread::sleep(Duration::from_millis(2));
            return Ok(None);
        }
        let text = self.interrupt("Stopped while waiting for the folder")?;
        self.read_metadata()?;
        if self.waiting.is_none() {
            // The folder became free at the last moment.
            self.diagnosis = Some("the wait for the folder took too long".into());
            return Ok(Some(text));
        }
        self.interrupted = false;
        self.failed = true;
        Ok(Some(format!(
            "Another command in this folder was still running after {} s. This call did not start and changed nothing.",
            self.longest_wait.as_secs()
        )))
    }

    pub fn poll(&mut self) -> io::Result<Option<String>> {
        self.read_metadata()?;
        if let Some(since) = self.waiting
            && self.child.try_wait()?.is_none()
        {
            return self.wait_for_folder(since);
        }
        if let (Some(end), Some(limit)) = (self.deadline, self.limit)
            && Instant::now() >= end
        {
            let quiet = self.live.quiet();
            let why = if idle::notable(quiet, limit) {
                format!("; {}", idle::reason(quiet))
            } else {
                String::new()
            };
            self.diagnosis = Some(format!("time limit of {} s{why}", limit.as_secs()));
            return self.interrupt("Time limit exceeded").map(Some);
        }
        let (pid, start) = (self.pid(), self.start);
        if let Some(idle) = &mut self.idle
            && idle.stuck(self.live.quiet(), || tree::activity(pid, start))
        {
            self.diagnosis = Some(idle::reason(self.live.quiet()));
            return self.interrupt("No activity").map(Some);
        }
        let eof = self.drain()?;
        if self.exceeded {
            self.diagnosis = Some(format!("output limit of {} bytes", self.most));
            return self.interrupt("Output limit exceeded").map(Some);
        }
        if let Some(status) = self.child.try_wait()? {
            self.read_metadata()?;
            self.failed = status.code() == Some(crate::TOOL_FAILED.into());
            if !status.success() && !self.failed() {
                return Err(io::Error::other("worker exit unconfirmed"));
            }
            // Everything the command itself wrote is already in the pipe. Its
            // detached processes can keep writing, so take only what is there.
            if !eof && self.may_outlive {
                self.drain_waiting()?;
            }
            if eof && self.is_file() && status.success() {
                return Ok(Some(String::new()));
            }
            if eof || self.may_outlive {
                let mut text = self.partial();
                self.raw_len = text.len();
                if !self.tail.is_empty() {
                    // The middle is easy to miss in a text of this size.
                    let note = format!(
                        "\n[The command printed {} bytes. Only the start and the end were kept.]",
                        self.taken
                    );
                    text.push_str(&note);
                }
                text.push_str(std::str::from_utf8(&self.metadata).map_err(io::Error::other)?);
                if self.raw_len == 0 && status.success() && !text.is_empty() {
                    text = if text == "\n[exit status: 0]" {
                        "(no output)".into()
                    } else {
                        format!("(no output){text}")
                    };
                }
                return Ok(Some(text));
            }
        }
        Ok(None)
    }

    pub fn interrupt(&mut self, reason: &str) -> io::Result<String> {
        self.interrupted = true;
        drop(self.child.stdin.take());
        if !tree::stop(self.pid(), self.start, &self.nonce)? {
            return Err(io::Error::other("tool may still be running"));
        }
        // A read may have announced a file since the last look.
        if self.most > MAX_BYTES {
            let _ = self.read_metadata();
        }
        let until = Instant::now() + Duration::from_secs(1);
        loop {
            let eof = self.drain()?;
            let exited = self.child.try_wait()?.is_some();
            if exited && eof {
                break;
            }
            if Instant::now() >= until {
                // The command may have finished just before the stop and left
                // a detached process with its pipe.
                if exited && self.may_outlive {
                    break;
                }
                return Err(io::Error::other("worker exit unconfirmed"));
            }
        }
        let reason = if self.exceeded {
            "Output limit exceeded"
        } else {
            reason
        };
        Ok(format!("{}\n{reason}. Effects may be partial.", self.raw()))
    }
}
