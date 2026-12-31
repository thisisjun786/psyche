// SPDX-License-Identifier: AGPL-3.0-only
//! Run a program that may talk to a server, and end it if it hangs.
use rustix::process::{Pid, Signal, kill_process_group};
use std::io::{self, Read};
use std::os::unix::process::CommandExt as _;
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

pub(super) struct Output {
    pub status: ExitStatus,
    pub text: String,
    pub errors: String,
}

/// `None` if it did not end in time. Its helpers end with it.
pub(super) fn run(mut command: Command, limit: Duration) -> io::Result<Option<Output>> {
    let mut child = command
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let read = |from: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            if let Some(mut from) = from {
                let _ = from.read_to_end(&mut bytes);
            }
            String::from_utf8_lossy(&bytes).into_owned()
        })
    };
    let text = read(child.stdout.take().map(|pipe| Box::new(pipe) as _));
    let errors = read(child.stderr.take().map(|pipe| Box::new(pipe) as _));
    let until = Instant::now() + limit;
    let mut pause = Duration::from_millis(1);
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break Some(status);
        }
        if Instant::now() >= until {
            if let Some(group) = i32::try_from(child.id()).ok().and_then(Pid::from_raw) {
                let _ = kill_process_group(group, Signal::KILL);
            }
            child.wait()?;
            break None;
        }
        std::thread::sleep(pause);
        pause = (pause * 2).min(Duration::from_millis(20));
    };
    let joined = |thread: std::thread::JoinHandle<String>| thread.join().unwrap_or_default();
    let Some(status) = status else {
        return Ok(None);
    };
    Ok(Some(Output {
        status,
        text: joined(text),
        errors: joined(errors),
    }))
}
