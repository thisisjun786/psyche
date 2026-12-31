// SPDX-License-Identifier: AGPL-3.0-only
//! Run a model's JavaScript in a process of its own. That process has no
//! files, network or programs to reach. It proposes tool calls over a pipe,
//! and the host answers them.
mod engine;
mod wire;

use psys_outlets::BoxFuture;
use psys_outlets::script::{MAX_TIME, RunningScript, ScriptReply, ScriptStep, Scripts, Stored};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, ExitCode, Stdio};
use std::time::{Duration, Instant};
use tokio::sync::mpsc as replies;

const FLAG: &str = "--code-mode";
/// A busy computer may take a while to start a program.
const START: Duration = Duration::from_secs(10);
/// The engine notices its own limit first and can still say what it printed.
const GRACE: Duration = Duration::from_secs(2);

/// Call this first in the `main` of a program that serves as the worker. With
/// the status it returns, exit at once. Any other start of the program gets
/// `None`.
pub fn worker_entry() -> Option<ExitCode> {
    (std::env::args_os().nth(1)?.as_os_str() == FLAG).then(engine::serve)
}

/// Runs scripts in `worker`, a trusted program that calls [`worker_entry`].
pub struct CodeMode {
    worker: PathBuf,
    time: Duration,
}

impl CodeMode {
    /// `worker` must be an absolute path.
    pub fn new(worker: PathBuf) -> Self {
        Self {
            worker,
            time: MAX_TIME,
        }
    }

    /// Shorten the time a script may compute.
    #[must_use]
    pub fn with_time(mut self, time: Duration) -> Self {
        self.time = time.min(MAX_TIME);
        self
    }
}

impl Scripts for CodeMode {
    fn start(&self, code: &str, stored: Stored) -> Result<Box<dyn RunningScript>, String> {
        if !self.worker.is_absolute() {
            return Err("the worker path is not absolute".into());
        }
        let mut child = Command::new(&self.worker)
            .arg(FLAG)
            .env_clear()
            .current_dir("/")
            // A terminal's interrupt reaches the host, which then ends this.
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| format!("cannot start the script worker: {error}"))?;
        let mut stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        let (send, requests) = std::sync::mpsc::channel::<Vec<u8>>();
        let (reply, received) = replies::unbounded_channel();
        // Each side speaks in turn, so one thread serves both pipes. It ends
        // when the process or this handle does.
        std::thread::spawn(move || {
            let mut lines = BufReader::new(stdout);
            loop {
                let line = wire::read(&mut lines, wire::FROM_WORKER);
                let over = line.is_none();
                if reply.send(line).is_err() || over {
                    return;
                }
                let Ok(request) = requests.recv() else { return };
                if stdin.write_all(&request).is_err() {
                    let _ = reply.send(None);
                    return;
                }
            }
        });
        Ok(Box::new(Script {
            child,
            send,
            received,
            start: Some(wire::Start {
                code: code.into(),
                ms: self.time.as_millis() as u64,
                stored,
            }),
            left: self.time,
        }))
    }
}

struct Script {
    child: Child,
    send: std::sync::mpsc::Sender<Vec<u8>>,
    received: replies::UnboundedReceiver<Option<String>>,
    start: Option<wire::Start>,
    left: Duration,
}

impl Script {
    async fn line(&mut self, within: Duration) -> Result<String, &'static str> {
        match tokio::time::timeout(within, self.received.recv()).await {
            Ok(Some(Some(line))) => Ok(line),
            Ok(_) => Err("the script worker ended unexpectedly"),
            Err(_) => Err(engine::TIMED_OUT),
        }
    }

    async fn step(&mut self, replies: Vec<ScriptReply>) -> Result<ScriptStep, &'static str> {
        let request = if let Some(start) = self.start.take() {
            match self.line(START).await {
                Ok(hello) if hello == wire::HELLO => {}
                _ => return Err("install psyche-worker of the same version as this program"),
            }
            wire::line(&start)
        } else {
            wire::line(&wire::replies(replies))
        };
        let sent = Instant::now();
        self.send
            .send(request)
            .map_err(|_| "the script worker ended unexpectedly")?;
        let answer = self.line(self.left + GRACE).await?;
        self.left = self.left.saturating_sub(sent.elapsed());
        serde_json::from_str::<wire::Step>(&answer)
            .map(Into::into)
            .map_err(|_| "the script worker sent an invalid message")
    }
}

impl RunningScript for Script {
    fn next(&mut self, replies: Vec<ScriptReply>) -> BoxFuture<'_, ScriptStep> {
        Box::pin(async move {
            self.step(replies).await.unwrap_or_else(|reason| {
                let _ = self.child.kill();
                ScriptStep::Failed {
                    reason: reason.into(),
                    output: String::new(),
                }
            })
        })
    }
}

impl Drop for Script {
    fn drop(&mut self) {
        // The process cannot start another one, so nothing outlives it.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
