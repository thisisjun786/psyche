// SPDX-License-Identifier: AGPL-3.0-only
//! Runs a program on the worker and ends it with everything it started.
//!
//! A program marks its descendants through the environment, which they inherit.
//! On Linux that finds them after a double fork, in a session of their own and
//! after the worker itself was killed. A process that hides on purpose, by
//! clearing its environment and leaving the group and its parent, is not
//! found. Use a sandbox to hold hostile code.
//!
//! On other systems only the process group and its descendants are known. If
//! the worker was killed and something of the group is left, the end stays
//! unconfirmed until it is gone. If it was killed before it wrote down which
//! process it had started, only a person can tell. See [`crate::spool::check`].
use crate::{
    key::fresh_id,
    ledger::BoxFuture,
    records::Exit,
    spool::Left,
    worker::{Ended, Runner, Task},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, io, path::PathBuf, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
    sync::mpsc,
    time::{Instant, sleep, timeout},
};

const MARK: &str = "PSYCHE_FLEET_RUN";
/// The end of the output that a result carries. Progress carries all of it.
const TAIL: usize = 64 << 10;
/// Output between two reports.
const CHUNK: usize = 64 << 10;
/// How long a program may take to end by itself after a stop.
const POLITE: Duration = Duration::from_secs(5);
/// How long the rest may take to disappear once it was killed.
const KILLED: Duration = Duration::from_secs(10);

/// The payload that this runner reads.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Program {
    /// The program and its arguments. No shell reads them.
    pub argv: Vec<String>,
    /// The worker's own folder unless given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
}

/// Runs a [`Program`] for each job.
#[derive(Clone, Debug, Default)]
pub struct Processes {
    hidden: Vec<String>,
}

impl Processes {
    /// Programs inherit the worker's environment, except variables whose names
    /// begin like this. Use it for the settings and keys of the product itself.
    #[must_use]
    pub fn without(prefixes: &[&str]) -> Self {
        Self {
            hidden: prefixes.iter().map(|p| p.to_string()).collect(),
        }
    }
}

impl Runner for Processes {
    fn run(&self, task: Task) -> BoxFuture<'static, Ended> {
        Box::pin(run(task, self.hidden.clone()))
    }

    fn recover(&self, left: Left) -> BoxFuture<'static, Ended> {
        Box::pin(async move {
            let Some(mark) = left.trace["mark"].as_str() else {
                return Ended::Terminated(Exit::note("it had not started"));
            };
            let pid = left.trace["pid"].as_u64().and_then(|n| n.try_into().ok());
            let group = Group {
                mark: format!("{MARK}={mark}"),
                pid,
                own: false,
            };
            match group.end().await {
                Ok(()) => Ended::Terminated(Exit::note("the worker was interrupted")),
                Err(why) => Ended::Unconfirmed(why.to_string()),
            }
        })
    }
}

fn failed(why: impl std::fmt::Display) -> Ended {
    Ended::Finished {
        ok: false,
        result: json!({ "error": why.to_string() }),
    }
}

async fn run(task: Task, hidden: Vec<String>) -> Ended {
    let program: Program = match serde_json::from_value(task.payload.clone()) {
        Ok(program) => program,
        Err(error) => return failed(format!("the payload is not a program: {error}")),
    };
    let [name, args @ ..] = program.argv.as_slice() else {
        return failed("the payload names no program");
    };
    // On disk before the start, so that nothing can run without a trace.
    let mark = match fresh_id("run") {
        Ok(mark) => mark,
        Err(error) => return failed(error),
    };
    if let Err(error) = task.trace(&json!({ "mark": mark })) {
        return failed(error);
    }
    let mut command = Command::new(name);
    for (name, _) in std::env::vars_os() {
        let text = name.to_string_lossy();
        if hidden.iter().any(|prefix| text.starts_with(prefix)) {
            command.env_remove(&name);
        }
    }
    command
        .args(args)
        .envs(&program.env)
        .env(MARK, &mark)
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(dir) = &program.dir {
        command.current_dir(dir);
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => return failed(format!("cannot start {name}: {error}")),
    };
    let group = Group {
        mark: format!("{MARK}={mark}"),
        pid: child.id(),
        own: true,
    };
    // Linux finds the run by its mark alone, so a failure here is no loss.
    let _ = task.trace(&json!({ "mark": mark, "pid": child.id() }));

    let (send, output) = mpsc::channel(4);
    for (name, pipe) in [
        ("stdout", child.stdout.take().map(boxed)),
        ("stderr", child.stderr.take().map(boxed)),
    ] {
        if let Some(pipe) = pipe {
            tokio::spawn(read(name, pipe, send.clone()));
        }
    }
    drop(send);
    let reports = tokio::spawn(relay(task.clone(), output));

    let exit = tokio::select! {
        status = child.wait() => Some(status),
        () = task.stopping() => None,
    };
    if exit.is_none() {
        // Let it save its work before it is ended by force.
        group.ask();
        let _ = timeout(POLITE, child.wait()).await;
    }
    // Also after a normal exit. What the program left behind in the background
    // would otherwise outlive the job unseen.
    if let Err(why) = group.end().await {
        return Ended::Unconfirmed(why.to_string());
    }
    let status = child.wait().await;
    // Nothing is left that could hold the pipes, so this ends.
    let tails = timeout(Duration::from_secs(5), reports).await;
    let tails = tails.ok().and_then(Result::ok).unwrap_or_default();
    let status = match status {
        Ok(status) => Exit {
            code: status.code(),
            signal: std::os::unix::process::ExitStatusExt::signal(&status),
            note: None,
        },
        Err(error) => Exit::note(error.to_string()),
    };
    if exit.is_none() {
        return Ended::Terminated(status);
    }
    let [stdout, stderr] = tails.map(|tail| String::from_utf8_lossy(&tail).into_owned());
    Ended::Finished {
        ok: status.code == Some(0),
        result: json!({"exit": status, "stdout": stdout, "stderr": stderr}),
    }
}

type Pipe = Box<dyn AsyncRead + Send + Unpin>;

fn boxed(pipe: impl AsyncRead + Send + Unpin + 'static) -> Pipe {
    Box::new(pipe)
}

async fn read(name: &'static str, mut pipe: Pipe, send: mpsc::Sender<(&'static str, Vec<u8>)>) {
    let mut buffer = vec![0; CHUNK];
    while let Ok(n @ 1..) = pipe.read(&mut buffer).await {
        if send.send((name, buffer[..n].to_vec())).await.is_err() {
            return;
        }
    }
}

/// Report the output about once a second and keep the end of it.
async fn relay(task: Task, mut output: mpsc::Receiver<(&'static str, Vec<u8>)>) -> [Vec<u8>; 2] {
    let mut tails = [Vec::new(), Vec::new()];
    let mut waiting = [Vec::new(), Vec::new()];
    let mut due = Instant::now();
    loop {
        let quiet = waiting.iter().all(Vec::is_empty);
        let more = tokio::select! {
            more = output.recv() => more,
            () = tokio::time::sleep_until(due), if !quiet => {
                flush(&task, &mut waiting, false);
                due = Instant::now() + Duration::from_secs(1);
                continue;
            }
        };
        let Some((name, bytes)) = more else {
            flush(&task, &mut waiting, true);
            return tails;
        };
        let which = usize::from(name == "stderr");
        waiting[which].extend(&bytes);
        let tail: &mut Vec<u8> = &mut tails[which];
        tail.extend(&bytes);
        let extra = tail.len().saturating_sub(TAIL);
        tail.drain(..extra);
        if waiting[which].len() >= CHUNK {
            flush(&task, &mut waiting, false);
        }
    }
}

fn flush(task: &Task, waiting: &mut [Vec<u8>; 2], end: bool) {
    for (name, bytes) in ["stdout", "stderr"].into_iter().zip(waiting) {
        // Leave a character that is cut in half for the next report.
        let cut = match std::str::from_utf8(bytes) {
            Err(error) if !end && error.error_len().is_none() => error.valid_up_to(),
            _ => bytes.len(),
        };
        if cut > 0 {
            let text = String::from_utf8_lossy(&bytes[..cut]).into_owned();
            // The result still carries the end of the output.
            let _ = task.progress(json!({ "stream": name, "text": text }));
            bytes.drain(..cut);
        }
    }
}

struct Group {
    /// `NAME=value` as it stands in the environment.
    mark: String,
    /// The first process, which also names the group.
    pid: Option<u32>,
    /// This worker started it a moment ago. After a restart the number could
    /// belong to somebody else.
    own: bool,
}

impl Group {
    fn ask(&self) {
        if let Some(pid) = self.leader() {
            let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::TERM);
        }
    }

    fn leader(&self) -> Option<rustix::process::Pid> {
        self.pid
            .filter(|_| self.own)
            .and_then(|pid| rustix::process::Pid::from_raw(pid.try_into().ok()?))
    }

    /// Kill everything and look until nothing is left. An error means that
    /// something is left or that nobody can tell.
    async fn end(&self) -> io::Result<()> {
        let deadline = Instant::now() + KILLED;
        let mut clear = 0;
        loop {
            let found = self.members()?;
            if found.is_empty() {
                // A process that was just forked can slip past one look.
                clear += 1;
                if clear == 2 {
                    return Ok(());
                }
            } else {
                clear = 0;
                if Instant::now() >= deadline {
                    let found: Vec<_> = found.iter().map(|m| m.pid.to_string()).collect();
                    let found = found.join(", ");
                    return Err(io::Error::other(format!("still running: process {found}")));
                }
                self.kill(&found)?;
            }
            sleep(Duration::from_millis(20)).await;
        }
    }
}

#[derive(Debug)]
struct Member {
    pid: u32,
    parent: u32,
    group: u32,
    /// Names the process together with its number. 0 where unknown.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    start: u64,
    marked: bool,
}

/// Keep the marked processes, the group and all their descendants.
fn family(all: Vec<Member>, group: Option<u32>) -> Vec<Member> {
    let mut known: std::collections::HashSet<u32> = all
        .iter()
        .filter(|m| m.marked || group == Some(m.group))
        .map(|m| m.pid)
        .collect();
    loop {
        let before = known.len();
        let children = all.iter().filter(|m| known.contains(&m.parent));
        let children: Vec<_> = children.map(|m| m.pid).collect();
        known.extend(children);
        if known.len() == before {
            break;
        }
    }
    all.into_iter().filter(|m| known.contains(&m.pid)).collect()
}

#[cfg(target_os = "linux")]
impl Group {
    fn members(&self) -> io::Result<Vec<Member>> {
        let mut all = Vec::new();
        for entry in std::fs::read_dir("/proc")? {
            let Ok(pid) = entry?.file_name().to_string_lossy().parse() else {
                continue;
            };
            if let Some(mut member) = Member::read(pid)? {
                // Another user's process cannot be read. It then counts only
                // through its group or its parent.
                member.marked = std::fs::read(format!("/proc/{pid}/environ"))
                    .is_ok_and(|env| env.split(|b| *b == 0).any(|v| v == self.mark.as_bytes()));
                all.push(member);
            }
        }
        // A number from before a restart can belong to somebody else by now.
        // The mark cannot.
        Ok(family(all, self.pid.filter(|_| self.own)))
    }

    fn kill(&self, found: &[Member]) -> io::Result<()> {
        use rustix::process::{Pid, PidfdFlags, Signal, pidfd_open, pidfd_send_signal};
        for member in found {
            let Some(pid) = i32::try_from(member.pid).ok().and_then(Pid::from_raw) else {
                continue;
            };
            // Hold the process first and then make sure that it is the one
            // that was found. The number could have been given out again.
            let Ok(fd) = pidfd_open(pid, PidfdFlags::empty()) else {
                continue;
            };
            if Member::read(member.pid)?.is_some_and(|now| now.start == member.start) {
                // One that may not be killed is found again by the next look.
                let _ = pidfd_send_signal(&fd, Signal::KILL);
            }
        }
        Ok(())
    }
}

#[cfg(target_os = "linux")]
impl Member {
    /// `None` if the process has ended, also if nobody has collected it yet.
    fn read(pid: u32) -> io::Result<Option<Self>> {
        let stat = match std::fs::read(format!("/proc/{pid}/stat")) {
            Ok(stat) => stat,
            Err(e) if matches!(e.raw_os_error(), Some(2 | 3)) => return Ok(None),
            Err(e) => return Err(e),
        };
        // The name can hold any character, also spaces and parentheses.
        let stat = String::from_utf8_lossy(&stat);
        let malformed = || io::Error::other("the process list cannot be read");
        let (_, rest) = stat.rsplit_once(')').ok_or_else(malformed)?;
        let fields: Vec<_> = rest.split_ascii_whitespace().collect();
        let number = |at: usize| -> io::Result<i64> {
            let field = fields.get(at).and_then(|field| field.parse().ok());
            field.ok_or_else(malformed)
        };
        if matches!(fields.first(), Some(&("Z" | "X" | "x"))) {
            return Ok(None);
        }
        Ok(Some(Self {
            pid,
            parent: u32::try_from(number(1)?).unwrap_or(0),
            group: u32::try_from(number(2)?).unwrap_or(0),
            start: number(19)?.unsigned_abs(),
            marked: false,
        }))
    }
}

#[cfg(not(target_os = "linux"))]
impl Group {
    fn members(&self) -> io::Result<Vec<Member>> {
        let Some(group) = self.pid else {
            // The worker died between the start and writing the number down.
            return Err(io::Error::other(format!(
                "the worker ended before it noted which process it started; look for one with {} in \
                 its environment",
                self.mark
            )));
        };
        let listed = std::process::Command::new("ps")
            .args(["-axo", "pid=,ppid=,pgid=,stat="])
            .output()?;
        let malformed = || io::Error::other("the process list cannot be read");
        if !listed.status.success() {
            return Err(malformed());
        }
        let mut all = Vec::new();
        for line in String::from_utf8_lossy(&listed.stdout).lines() {
            let fields: Vec<_> = line.split_ascii_whitespace().collect();
            let [pid, parent, group, stat] = fields[..] else {
                return Err(malformed());
            };
            if !stat.starts_with('Z') {
                all.push(Member {
                    pid: pid.parse().map_err(|_| malformed())?,
                    parent: parent.parse().map_err(|_| malformed())?,
                    group: group.parse().map_err(|_| malformed())?,
                    start: 0,
                    marked: false,
                });
            }
        }
        Ok(family(all, Some(group)))
    }

    fn kill(&self, found: &[Member]) -> io::Result<()> {
        use rustix::process::{Pid, Signal, kill_process};
        if !self.own {
            return Err(io::Error::other(
                "something in the process group of an earlier worker is left",
            ));
        }
        for member in found {
            if let Some(pid) = i32::try_from(member.pid).ok().and_then(Pid::from_raw) {
                let _ = kill_process(pid, Signal::KILL);
            }
        }
        Ok(())
    }
}

/// The payload for a program, for callers that build one.
impl From<Program> for Value {
    fn from(program: Program) -> Self {
        json!(program)
    }
}
