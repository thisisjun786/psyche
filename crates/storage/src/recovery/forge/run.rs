// SPDX-License-Identifier: AGPL-3.0-only
//! Run a program that may talk to a server, and end it if it hangs.
use rustix::process::{Pid, Signal, kill_process_group};
use std::io::{self, Read};
use std::os::unix::process::CommandExt as _;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::{Duration, Instant};

/// How long to read on after the program ended. Something it left running, such
/// as a job of a hook, can hold its output open for ever.
const REST: Duration = Duration::from_secs(2);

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
    let read = |mut from: Option<Box<dyn Read + Send>>| {
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let (done, end) = mpsc::channel::<()>();
        let into = bytes.clone();
        std::thread::spawn(move || {
            // Dropped at the end, which tells that everything is there.
            let _done = done;
            let mut chunk = [0; 16 * 1024];
            while let Some(read) = from.as_mut().and_then(|from| from.read(&mut chunk).ok())
                && read > 0
            {
                let mut bytes = into.lock().unwrap_or_else(PoisonError::into_inner);
                bytes.extend_from_slice(&chunk[..read]);
            }
        });
        (bytes, end)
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
    let Some(status) = status else {
        return Ok(None);
    };
    let until = Instant::now() + REST;
    let joined = |(bytes, end): (Arc<Mutex<Vec<u8>>>, mpsc::Receiver<()>)| {
        let _ = end.recv_timeout(until.saturating_duration_since(Instant::now()));
        let bytes = bytes.lock().unwrap_or_else(PoisonError::into_inner);
        String::from_utf8_lossy(&bytes).into_owned()
    };
    Ok(Some(Output {
        status,
        text: joined(text),
        errors: joined(errors),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_job_left_behind_does_not_hold_up_the_answer() {
        let mut command = Command::new("sh");
        command.args(["-c", "echo done; echo why >&2; sleep 30 &"]);
        let start = Instant::now();
        let out = run(command, Duration::from_secs(20)).unwrap().unwrap();
        assert!(start.elapsed() < Duration::from_secs(15));
        assert!(out.status.success());
        assert_eq!((&*out.text, &*out.errors), ("done\n", "why\n"));
    }
}
