// SPDX-License-Identifier: AGPL-3.0-only
//! One `psyche rpc` process for each open session.
use crate::protocol::{Event, Request};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, Command},
    sync::{
        mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel},
        oneshot,
    },
    task::JoinHandle,
    time::timeout,
};

/// Core needs up to 10 s to confirm that its tools have stopped.
const STOPS_WITHIN: Duration = Duration::from_secs(15);
/// Memory work can still run after the last answer.
const CLOSES_WITHIN: Duration = Duration::from_secs(20);
const DIAGNOSTICS: usize = 4096;

pub enum Life {
    Event(Box<Event>),
    /// The process ended by itself or never started.
    Gone(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// Let finished work settle.
    Idle,
    /// Cancel the run and its tools.
    Now,
}

pub struct Core {
    requests: UnboundedSender<Request>,
    end: oneshot::Sender<End>,
    task: JoinHandle<()>,
}

pub struct Launch<'a> {
    pub program: &'a Path,
    pub folder: PathBuf,
    /// Settings that must mean the same in every folder.
    pub paths: &'a [(&'static str, PathBuf)],
    pub session: &'a str,
    /// The name of the chat, for the promises made in it.
    pub origin: String,
    /// Earlier processes of the same session. Only one can hold its journal.
    pub after: Vec<JoinHandle<()>>,
}

impl Core {
    /// Start in the background and report everything as this `generation`.
    pub fn open(launch: Launch, generation: u64, lives: UnboundedSender<(u64, Life)>) -> Self {
        let (requests, queue) = unbounded_channel();
        let (end, ended) = oneshot::channel();
        let mut command = Command::new(launch.program);
        command
            .args(["rpc", "--session", launch.session])
            .current_dir(launch.folder)
            .envs(launch.paths.iter().map(|(name, path)| (name, path)))
            .env(crate::pieria::reports::ORIGIN, launch.origin)
            // The agent's tools have no use for the bot.
            .env_remove(super::TOKEN)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // Ctrl+C must reach the core once, from the gateway.
            .process_group(0)
            .kill_on_drop(true);
        let task = tokio::spawn(async move {
            for earlier in launch.after {
                let _ = earlier.await;
            }
            let report = |life| {
                let _ = lives.send((generation, life));
            };
            match command.spawn() {
                Ok(child) => {
                    if let Some(cause) = serve(child, queue, ended, &report).await {
                        report(Life::Gone(cause));
                    }
                }
                Err(_) => report(Life::Gone("Psyche could not start in this folder.".into())),
            }
        });
        Self {
            requests,
            end,
            task,
        }
    }

    pub fn send(&self, request: Request) {
        // A core that is gone reports it separately.
        let _ = self.requests.send(request);
    }

    /// End the process. The handle finishes once it has exited.
    pub fn end(self, how: End) -> JoinHandle<()> {
        let _ = self.end.send(how);
        self.task
    }
}

/// Holds the input open until aborted, because its end is a request to finish.
async fn write(mut input: tokio::process::ChildStdin, mut queue: UnboundedReceiver<Request>) {
    while let Some(request) = queue.recv().await {
        let Ok(mut line) = serde_json::to_vec(&request) else {
            continue;
        };
        line.push(b'\n');
        if input.write_all(&line).await.is_err() || input.flush().await.is_err() {
            break;
        }
    }
    std::future::pending().await
}

/// Keep only the end, where the cause is.
async fn diagnostics(mut output: tokio::process::ChildStderr) -> String {
    let (mut kept, mut buffer) = (Vec::new(), [0; 1024]);
    while let Ok(count @ 1..) = output.read(&mut buffer).await {
        kept.extend_from_slice(&buffer[..count]);
        let extra = kept.len().saturating_sub(DIAGNOSTICS);
        kept.drain(..extra);
    }
    let text = String::from_utf8_lossy(&kept);
    let last = text.lines().rev().find(|line| !line.trim().is_empty());
    let last = last.unwrap_or("Psyche ended without giving a reason.");
    last.strip_prefix("psyche: ").unwrap_or(last).into()
}

/// Why the process ended, unless the gateway asked for it.
async fn serve(
    mut child: Child,
    queue: UnboundedReceiver<Request>,
    mut ended: oneshot::Receiver<End>,
    report: &impl Fn(Life),
) -> Option<String> {
    let (Some(input), Some(output), Some(errors)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        return Some("Psyche started without its pipes.".into());
    };
    let writer = tokio::spawn(write(input, queue));
    let errors = tokio::spawn(diagnostics(errors));
    let mut lines = BufReader::new(output).lines();
    let how = loop {
        tokio::select! {
            how = &mut ended => break how.unwrap_or(End::Now),
            line = lines.next_line() => match line {
                Ok(Some(line)) => {
                    // A newer core may know more events.
                    if let Ok(event) = serde_json::from_str(&line) {
                        report(Life::Event(Box::new(event)));
                    }
                }
                _ => {
                    writer.abort();
                    finish(&mut child, STOPS_WITHIN).await;
                    // A tool that outlived the core may hold the pipe.
                    let cause = timeout(Duration::from_secs(1), errors).await;
                    let cause = cause.ok().and_then(Result::ok);
                    return Some(cause.unwrap_or_else(|| "Psyche ended.".into()));
                }
            },
        }
    };
    // A full pipe would keep the core from exiting.
    let rest = tokio::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });
    let settled = how == End::Idle && {
        writer.abort();
        timeout(CLOSES_WITHIN, child.wait()).await.is_ok()
    };
    // A second signal would make the core give up on its tools.
    if !settled
        && let Some(pid) = child.id().and_then(|id| i32::try_from(id).ok())
        && let Some(pid) = rustix::process::Pid::from_raw(pid)
    {
        let _ = rustix::process::kill_process(pid, rustix::process::Signal::TERM);
    }
    finish(&mut child, STOPS_WITHIN).await;
    for task in [writer, rest] {
        task.abort();
    }
    errors.abort();
    None
}

async fn finish(child: &mut Child, within: Duration) {
    if timeout(within, child.wait()).await.is_err() {
        let _ = child.kill().await;
    }
}
