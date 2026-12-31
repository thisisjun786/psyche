// SPDX-License-Identifier: AGPL-3.0-only
//! A server this process starts, one JSON message per line on its pipes.
use super::{Failure, reply, tools_changed};
use crate::output::MAX_BYTES;
use crate::tree;
use serde_json::Value;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio as Pipe};
use std::sync::{
    Arc, Mutex, MutexGuard, PoisonError,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

/// What a program needs to run at all. Everything else has to be named.
const ALWAYS: [&str; 10] = [
    "PATH", "HOME", "USER", "LOGNAME", "SHELL", "TERM", "LANG", "LC_ALL", "TMPDIR", "TZ",
];
/// How long a server may take to end after its input closes.
const GRACE: Duration = Duration::from_millis(500);
/// The end of its error output, shown only if it does not start.
const TAIL: usize = 500;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the threads on the pipes share with the callers.
#[derive(Default)]
struct Shared {
    /// Dropping it closes the server's input.
    input: Mutex<Option<mpsc::Sender<String>>>,
    waiting: Mutex<HashMap<u64, oneshot::Sender<Value>>>,
    ended: AtomicBool,
    changed: AtomicBool,
    errors: Mutex<Vec<u8>>,
}

impl Shared {
    fn send(&self, message: &Value) -> bool {
        let line = format!("{message}\n");
        lock(&self.input)
            .as_ref()
            .is_some_and(|input| input.send(line).is_ok())
    }

    fn read(&self, output: impl Read) {
        let mut output = BufReader::new(output);
        let mut line = Vec::new();
        loop {
            line.clear();
            let limit = MAX_BYTES as u64 + 1;
            match output.by_ref().take(limit).read_until(b'\n', &mut line) {
                Ok(1..=MAX_BYTES) => {}
                // The end, a broken pipe or a message without an end.
                _ => break,
            }
            // Some servers print a banner to their output. Skip such a line.
            let Ok(message) = serde_json::from_slice::<Value>(&line) else {
                continue;
            };
            if message.get("method").is_some() {
                if tools_changed(&message) {
                    self.changed.store(true, Ordering::Release);
                }
                if let Some(reply) = reply(&message) {
                    self.send(&reply);
                }
            } else if let Some(id) = message["id"].as_u64()
                && let Some(waiter) = lock(&self.waiting).remove(&id)
            {
                let _ = waiter.send(message);
            }
        }
        self.ended.store(true, Ordering::Release);
        // Whoever still waits learns that no answer will come.
        lock(&self.waiting).clear();
    }

    fn keep_errors(&self, mut errors: impl Read) {
        let mut part = [0; 1024];
        while let Ok(n @ 1..) = errors.read(&mut part) {
            let mut tail = lock(&self.errors);
            tail.extend_from_slice(&part[..n]);
            let extra = tail.len().saturating_sub(TAIL);
            tail.drain(..extra);
        }
    }
}

pub(super) struct Stdio {
    pid: u32,
    start: u64,
    marker: String,
    /// Gone once the whole tree was ended.
    child: Mutex<Option<Child>>,
    shared: Arc<Shared>,
}

impl Stdio {
    pub fn start(
        command: &str,
        args: &[String],
        env: &[String],
        folder: &Path,
    ) -> Result<Self, String> {
        let mut random = [0; 16];
        std::fs::File::open("/dev/urandom")
            .and_then(|mut file| file.read_exact(&mut random))
            .map_err(|error| format!("cannot start: {error}"))?;
        let marker = format!("{:032x}", u128::from_be_bytes(random));
        let mut program = Command::new(command);
        program
            .args(args)
            .current_dir(folder)
            .env_clear()
            .stdin(Pipe::piped())
            .stdout(Pipe::piped())
            .stderr(Pipe::piped());
        for name in ALWAYS.into_iter().chain(env.iter().map(String::as_str)) {
            if let Some(value) = std::env::var_os(name) {
                program.env(name, value);
            }
        }
        // The same marks a tool worker carries, so the same code finds and
        // ends everything the server starts.
        program.env("PSYCHE_LAUNCH", &marker);
        // SAFETY: setsid is async-signal-safe, and needs no shared state.
        unsafe {
            program.pre_exec(|| {
                if libc::setsid() < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = program
            .spawn()
            .map_err(|error| format!("cannot start {command:?}: {error}"))?;
        let pid = child.id();
        let pipes = (child.stdin.take(), child.stdout.take(), child.stderr.take());
        let shared = Arc::new(Shared::default());
        // From here on dropping `link` ends the program.
        let mut link = Self {
            pid,
            start: 0,
            marker,
            child: Mutex::new(Some(child)),
            shared: shared.clone(),
        };
        link.start = tree::started(pid).map_err(|error| format!("cannot start: {error}"))?;
        let (Some(mut stdin), Some(stdout), Some(stderr)) = pipes else {
            return Err("cannot start: no pipes".into());
        };
        let (input, lines) = mpsc::channel::<String>();
        *lock(&shared.input) = Some(input);
        let thread = |work: Box<dyn FnOnce() + Send>| {
            let made = std::thread::Builder::new().spawn(work);
            made.map(drop)
                .map_err(|error| format!("cannot start: {error}"))
        };
        thread(Box::new(move || {
            for line in lines {
                if stdin.write_all(line.as_bytes()).is_err() {
                    break;
                }
            }
        }))?;
        let reader = shared.clone();
        thread(Box::new(move || reader.read(stdout)))?;
        thread(Box::new(move || shared.keep_errors(stderr)))?;
        Ok(link)
    }

    pub fn alive(&self) -> bool {
        !self.shared.ended.load(Ordering::Acquire) && lock(&self.shared.input).is_some()
    }

    pub fn changed(&self) -> bool {
        self.shared.changed.swap(false, Ordering::AcqRel)
    }

    /// The end of the server's error output, for a server that did not start.
    pub fn diagnosis(&self) -> String {
        // The program has ended or misbehaved. Let the last lines arrive.
        std::thread::sleep(Duration::from_millis(20));
        let tail = String::from_utf8_lossy(&lock(&self.shared.errors)).into_owned();
        let tail = tail.trim();
        if tail.is_empty() {
            String::new()
        } else {
            format!(". Its last output: {tail}")
        }
    }

    pub fn notify(&self, message: &Value) {
        self.shared.send(message);
    }

    pub async fn request(&self, id: u64, message: &Value) -> Result<Value, Failure> {
        let (send, answer) = oneshot::channel();
        lock(&self.shared.waiting).insert(id, send);
        // The reader marks the end first and clears the waiters second.
        if self.shared.ended.load(Ordering::Acquire) || !self.shared.send(message) {
            lock(&self.shared.waiting).remove(&id);
            return Err(Failure::Refused("the server has ended".into()));
        }
        answer
            .await
            .map_err(|_| Failure::Lost("the server ended without an answer".into()))
    }

    /// End the server and everything it started. True once all of it is gone.
    /// Closing the input asks first, as the protocol wants.
    pub fn close(&self) -> bool {
        let mut held = lock(&self.child);
        let Some(child) = held.as_mut() else {
            return true;
        };
        lock(&self.shared.input).take();
        let deadline = Instant::now() + GRACE;
        let ended = |child: &mut Child| !matches!(child.try_wait(), Ok(None));
        while !ended(child) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        let stop = || tree::stop(self.pid, self.start, &self.marker);
        let mut gone = matches!(stop(), Ok(true));
        if !gone {
            // A program can overwrite the mark in its own environment, or run
            // something outside its tree. Its group is still ours to end.
            if !ended(child) {
                // SAFETY: the leader is our unreaped child, so its number and
                // its group cannot belong to anyone else.
                unsafe { libc::kill(-(self.pid as i32), libc::SIGKILL) };
            }
            let _ = child.wait();
            gone = matches!(stop(), Ok(true));
        }
        let _ = child.wait();
        self.shared.ended.store(true, Ordering::Release);
        if gone {
            *held = None;
        }
        gone
    }
}

impl Drop for Stdio {
    fn drop(&mut self) {
        self.close();
    }
}
