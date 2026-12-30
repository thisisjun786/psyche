// SPDX-License-Identifier: AGPL-3.0-only
//! Private process transport. The journal-facing adapter owns the only
//! production call site. The request travels over stdin to the worker.
use crate::CLEANUP_UNCONFIRMED;
use crate::Kept;
use crate::catalog::{Access, Action, WORKER_HELLO, is_web, parse};
use crate::output::MAX_BYTES;
use crate::tree;
use std::fs::File;
use std::io::{self, PipeReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

pub(crate) struct Process {
    pub(super) child: Child,
    pub start: u64,
    pub nonce: String,
    request: Vec<u8>,
    output: PipeReader,
    bytes: Vec<u8>,
    /// Bytes taken from the pipe, including any dropped over the limit.
    taken: usize,
    metadata: Vec<u8>,
    file_output: bool,
    confined: bool,
    /// A detached process may still hold the output pipe after the worker.
    may_outlive: bool,
    pub cut: Option<usize>,
    diagnosis: Option<String>,
    exceeded: bool,
    failed: bool,
    pub interrupted: bool,
    pub raw_len: usize,
    limit: Option<Duration>,
    deadline: Option<Instant>,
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

impl Process {
    pub fn partial(&self) -> String {
        let raw = String::from_utf8_lossy(&self.bytes);
        match &self.diagnosis {
            // Record masks partial hidden values at the very end of this text.
            Some(reason) => format!("[stopped: {reason}; effects may be partial]\n{raw}"),
            None => raw.into_owned(),
        }
    }

    pub fn gated(
        worker: &Path,
        root: &Path,
        name: &str,
        args: &str,
        access: Access,
        search: Option<&str>,
        kept: &Kept,
    ) -> io::Result<Self> {
        let mut random = [0; 16];
        File::open("/dev/urandom")?.read_exact(&mut random)?;
        let nonce = format!("{:032x}", u128::from_be_bytes(random));
        // A length-prefixed name leaves the exact argument bytes intact.
        // A zero-length frame is a refusal, never an executable request.
        let size = name.len().saturating_add(args.len());
        let mut request = Vec::new();
        let limit = if size > MAX_BYTES {
            None
        } else {
            request.extend_from_slice(&(name.len() as u32).to_be_bytes());
            request.extend_from_slice(name.as_bytes());
            request.extend_from_slice(args.as_bytes());
            match parse(name, args) {
                Ok(Action::Shell { timeout, .. }) => Some(Duration::from_secs(timeout)),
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
        let mut command = Command::new(worker);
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
            if [&b"PSYCHE_"[..], b"ICARUS_", b"RIYA_"]
                .iter()
                .any(|prefix| bytes.starts_with(prefix))
            {
                command.env_remove(name);
            }
        }
        command.env("PSYCHE_LAUNCH", &nonce);
        if let Some(url) = search
            && is_web(name)
        {
            command.env(crate::SEARCH_URL, url);
        }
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
            taken: 0,
            metadata: Vec::new(),
            file_output: name != "shell",
            confined: access == Access::Confined && name == "shell",
            may_outlive: access == Access::Full && name == "shell",
            cut: None,
            diagnosis: None,
            exceeded: false,
            failed: false,
            interrupted: false,
            raw_len: 0,
            limit,
            deadline: None,
        })
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    pub fn failed(&self) -> bool {
        self.failed
    }

    /// Whether the sandbox refused part of a command that still exited zero,
    /// as in `python3 job.py | tail`. The exit status covers only the end.
    pub fn denied(&self) -> bool {
        self.confined
            && !self.failed
            && self
                .bytes
                .split(|&b| b == b'\n')
                .map(<[u8]>::trim_ascii_end)
                .any(|line| {
                    line.ends_with(b": Permission denied")
                        || line.ends_with(b": Operation not permitted")
                })
    }

    pub fn release(&mut self) -> io::Result<()> {
        let mut gate = self.child.stdin.take().ok_or(io::ErrorKind::BrokenPipe)?;
        gate.write_all(&std::mem::take(&mut self.request))?;
        self.deadline = self.limit.map(|duration| Instant::now() + duration);
        Ok(())
    }

    fn drain(&mut self) -> io::Result<bool> {
        let mut chunk = [0; 16384];
        match self.output.read(&mut chunk) {
            Ok(0) => Ok(true),
            Ok(n) => {
                self.taken += n;
                let keep = n.min(MAX_BYTES - self.bytes.len());
                self.bytes.extend_from_slice(&chunk[..keep]);
                self.exceeded |= keep < n;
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
        if self
            .metadata
            .windows(CLEANUP_UNCONFIRMED.len())
            .any(|line| line == CLEANUP_UNCONFIRMED.as_bytes())
        {
            self.diagnosis = Some("cleanup unconfirmed".into());
            // Collect output already in the pipe without waiting for EOF.
            while !self.exceeded {
                let before = self.bytes.len();
                if self.drain()? || self.bytes.len() == before {
                    break;
                }
            }
            return Err(io::Error::other("worker cleanup unconfirmed"));
        }
        Ok(())
    }

    pub fn poll(&mut self) -> io::Result<Option<String>> {
        self.read_metadata()?;
        if let (Some(end), Some(limit)) = (self.deadline, self.limit)
            && Instant::now() >= end
        {
            self.diagnosis = Some(format!("time limit of {} s", limit.as_secs()));
            return self.interrupt("Time limit exceeded").map(Some);
        }
        let eof = self.drain()?;
        if self.exceeded {
            self.diagnosis = Some(format!("output limit of {MAX_BYTES} bytes"));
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
                // The worker has already confirmed its cleanup, so there is
                // nothing to stop. The dropped output must still be reported.
                if self.exceeded {
                    self.diagnosis = Some(format!("output limit of {MAX_BYTES} bytes"));
                    self.interrupted = true;
                    return Ok(Some(self.partial()));
                }
            }
            if eof || self.may_outlive {
                let mut text = self.partial();
                self.raw_len = text.len();
                if self.file_output {
                    if !self.metadata.is_empty() {
                        let bytes = self
                            .metadata
                            .as_slice()
                            .try_into()
                            .map_err(|_| io::ErrorKind::InvalidData)?;
                        let cut = u32::from_be_bytes(bytes) as usize;
                        if !text.is_char_boundary(cut) {
                            return Err(io::ErrorKind::InvalidData.into());
                        }
                        self.cut = Some(cut);
                    }
                    return Ok(Some(text));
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
        Ok(format!(
            "{}\n{reason}. Effects may be partial.",
            String::from_utf8_lossy(&self.bytes)
        ))
    }
}
