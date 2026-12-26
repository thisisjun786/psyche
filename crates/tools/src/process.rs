//! Private process transport. The journal-facing adapter owns the only
//! production call site. Neither a command nor its arguments go in argv.
use crate::catalog::{Action, parse};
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
    child: Child,
    pub start: u64,
    pub nonce: String,
    request: Vec<u8>,
    output: PipeReader,
    bytes: Vec<u8>,
    exceeded: bool,
    failed: bool,
    pub interrupted: bool,
    pub raw_len: usize,
    limit: Option<Duration>,
    deadline: Option<Instant>,
}

impl Process {
    pub fn partial(&self) -> String {
        String::from_utf8_lossy(&self.bytes).into_owned()
    }

    pub fn gated(worker: &Path, root: &Path, name: &str, args: &str) -> io::Result<Self> {
        Self::gated_with(worker, root, name, args, false)
    }

    pub fn gated_with(
        worker: &Path,
        root: &Path,
        name: &str,
        args: &str,
        confined: bool,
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
        if confined || name != "shell" {
            command.env_clear();
        }
        if confined {
            command.arg("--confined");
        }
        command
            .current_dir(root)
            .env_remove("ICARUS_API_KEY")
            .env_remove("ICARUS_BASE_URL")
            .env("PSYCHE_LAUNCH", &nonce)
            .stdin(Stdio::piped())
            .stdout(writer)
            .stderr(Stdio::piped());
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
        let start = match tree::started(child.id()) {
            Ok(start) => start,
            Err(e) => {
                drop(child.stdin.take());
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

    pub fn poll(&mut self) -> io::Result<Option<String>> {
        if self.deadline.is_some_and(|end| Instant::now() >= end) {
            return self.interrupt("Time limit exceeded").map(Some);
        }
        let eof = self.drain()?;
        if self.exceeded {
            return self.interrupt("Output limit exceeded").map(Some);
        }
        if let Some(status) = self.child.try_wait()? {
            self.failed = status.code() == Some(crate::TOOL_FAILED.into());
            if !status.success() && !self.failed() {
                return Err(io::Error::other("worker exit unconfirmed"));
            }
            if eof {
                let mut text = self.partial();
                self.raw_len = text.len();
                if let Some(metadata) = self.child.stderr.take() {
                    metadata.take(4096).read_to_string(&mut text)?;
                }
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
        while !self.drain()? || self.child.try_wait()?.is_none() {
            if Instant::now() >= until {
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
