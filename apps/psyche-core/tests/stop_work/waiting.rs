// SPDX-License-Identifier: AGPL-3.0-only
//! Another process holds engine storage while it withdraws a message.
//! A person's stop must not wait for that process.
use super::{
    rpc::{Rpc, reply},
    support::{self, Gateway},
};
use psys_types::Format;
use serde_json::json;
use std::{
    fs::{self, File},
    io::Write,
    os::unix::process::ExitStatusExt,
    path::Path,
    process::{Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

const WAITING: &str = "waiting for engine storage (a write or withdrawal may be running)";
/// Storage gives up by itself after three seconds. A later stop would only
/// have met that limit.
const AT_ONCE: Duration = Duration::from_millis(1500);
const LIMIT: Duration = Duration::from_secs(10);

fn withdrawing(root: &Path) -> File {
    let lock = File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join("sessions/engines.json.lock"))
        .unwrap();
    lock.lock().unwrap();
    lock
}

fn command(root: &Path, gateway: &Gateway, mode: &str, format: Format) -> Command {
    fs::create_dir_all(root.join("work")).unwrap();
    fs::create_dir_all(root.join("sessions")).unwrap();
    let mut command = support::binary();
    command
        .current_dir(root.join("work"))
        .env("PSYCHE_HOME", root)
        .env("PSYCHE_ENGINES", "none")
        .env("PSYCHE_FORMAT", format.name())
        .env("ICARUS_BASE_URL", gateway.base_url())
        .env("ICARUS_API_KEY", "fixture-only")
        .args([mode, "--session", "parent", "--model", "fixture"])
        .stderr(File::create(root.join("stderr")).unwrap());
    command
}

/// Wait for the reason that the person sees, not for a guessed delay.
fn told(root: &Path, times: usize) {
    let start = Instant::now();
    loop {
        let text = fs::read_to_string(root.join("stderr")).unwrap();
        if text.matches(WAITING).count() == times {
            return;
        }
        assert!(start.elapsed() < LIMIT, "no reason for the wait: {text}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The withdrawal begins before the request or while the model answers.
fn turn(format: Format, answered: bool) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let path = root.to_owned();
    let (tx, held) = mpsc::channel();
    let mut first = answered;
    let gateway = Gateway::observed(vec![reply(format, None); 3], move |_| {
        if std::mem::take(&mut first) {
            tx.send(withdrawing(&path)).unwrap();
        }
        true
    });
    let mut rpc = Rpc::spawn(&mut command(root, &gateway, "rpc", format));
    rpc.until("ready");
    let early = (!answered).then(|| withdrawing(root));
    let run = rpc.prompt("Go.");
    let lock = early.unwrap_or_else(|| held.recv_timeout(LIMIT).unwrap());
    told(root, 1);
    let start = Instant::now();
    rpc.send(json!({"type":"stop","id":2,"run":run}));
    assert_eq!(rpc.until("stopped")["run"], run);
    assert!(start.elapsed() < AT_ONCE, "{:?}", start.elapsed());
    assert_eq!(gateway.requests().len(), usize::from(answered));

    // The same process stays usable. A wait that nobody stops goes on.
    rpc.send(json!({"type":"prompt","id":3,"text":"And now?"}));
    let next = rpc.until("accepted")["run"].clone();
    told(root, 2);
    drop(lock);
    let done = rpc.until("done");
    assert_eq!(done["run"], next);
    assert_eq!(done["answer"], "fresh-answer");
    assert_eq!(gateway.requests().len(), usize::from(answered) + 1);
    rpc.finish(0);
}

#[test]
fn a_turn_waiting_for_a_withdrawal_says_so_and_stops_at_once() {
    for format in [Format::Messages, Format::Responses] {
        for answered in [false, true] {
            turn(format, answered);
        }
    }
}

/// A message for the running turn waits for the same storage as the turn. The
/// stop behind it must wait for neither, and no request may follow it.
#[test]
fn a_stop_overtakes_a_message_that_still_waits() {
    for when in ["interrupt", "follow"] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let path = root.to_owned();
        let (tx, held) = mpsc::channel();
        let mut first = true;
        let format = Format::Responses;
        let gateway = Gateway::observed(vec![reply(format, None); 3], move |_| {
            if std::mem::take(&mut first) {
                tx.send(withdrawing(&path)).unwrap();
            }
            true
        });
        let mut rpc = Rpc::spawn(&mut command(root, &gateway, "rpc", format));
        rpc.until("ready");
        let run = rpc.prompt("Go.");
        let lock = held.recv_timeout(LIMIT).unwrap();
        told(root, 1);
        let start = Instant::now();
        rpc.send(json!({"type":"words","id":2,"run":run,"when":when,"text":"Use tabs."}));
        rpc.send(json!({"type":"stop","id":3,"run":run}));
        rpc.reaches("stopped");
        assert!(start.elapsed() < AT_ONCE, "{when}: {:?}", start.elapsed());
        drop(lock);
        // Long enough for a request that the message would have started.
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(gateway.requests().len(), 1, "{when}");
        rpc.send(json!({"type":"prompt","id":4,"text":"And now?"}));
        assert_eq!(rpc.reaches("done")["answer"], "fresh-answer");
        assert_eq!(gateway.requests().len(), 2, "{when}");
        rpc.finish(0);
    }
}

/// The same with Ctrl-C and with `/stop`, typed in the terminal.
#[test]
fn ctrl_c_and_a_typed_stop_overtake_a_message_that_still_waits() {
    for typed in [true, false] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let path = root.to_owned();
        let (tx, held) = mpsc::channel();
        let mut first = true;
        let format = Format::Responses;
        let gateway = Gateway::observed(vec![reply(format, None); 3], move |_| {
            if std::mem::take(&mut first) {
                tx.send(withdrawing(&path)).unwrap();
            }
            true
        });
        let mut child = command(root, &gateway, "chat", format)
            .stdin(Stdio::piped())
            .stdout(File::create(root.join("stdout")).unwrap())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        writeln!(input, "Go.").unwrap();
        let lock = held.recv_timeout(LIMIT).unwrap();
        told(root, 1);
        writeln!(input, "/interrupt Use tabs.").unwrap();
        let start = Instant::now();
        if typed {
            writeln!(input, "/stop").unwrap();
            while !fs::read_to_string(root.join("stdout"))
                .unwrap()
                .to_lowercase()
                .contains("stopped")
            {
                assert!(start.elapsed() < AT_ONCE, "not stopped");
                std::thread::sleep(Duration::from_millis(5));
            }
            drop(input);
        } else {
            // The message has to be on its way first.
            std::thread::sleep(Duration::from_millis(100));
            let pid = child.id().to_string();
            let kill = Command::new("kill").args(["-INT", &pid]).status().unwrap();
            assert!(kill.success());
        }
        let status = child.wait().unwrap();
        assert!(start.elapsed() < AT_ONCE, "{:?}", start.elapsed());
        assert_eq!(status.code(), Some(130), "{status}");
        drop(lock);
        assert_eq!(gateway.requests().len(), 1);
    }
}

#[test]
fn a_start_waiting_for_a_withdrawal_says_so_and_stops_at_once() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let gateway = Gateway::new(vec![reply(Format::Responses, None)]);
    for (name, signal) in [("-INT", 2), ("-TERM", 15)] {
        let mut start = command(root, &gateway, "run", Format::Responses);
        let lock = withdrawing(root);
        let mut child = start.arg("Go.").stdout(Stdio::null()).spawn().unwrap();
        told(root, 1);
        let at = Instant::now();
        let kill = Command::new("kill")
            .args([name, &child.id().to_string()])
            .status()
            .unwrap();
        assert!(kill.success());
        let status = child.wait().unwrap();
        assert!(at.elapsed() < AT_ONCE, "{:?}", at.elapsed());
        assert_eq!(status.signal(), Some(signal), "{status}");
        drop(lock);
    }
    assert!(gateway.requests().is_empty());
    // The abandoned starts left nothing behind that blocks the next one.
    let output = command(root, &gateway, "run", Format::Responses)
        .arg("Go.")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

/// Take storage once the process has opened its journal, which is after its
/// own first look at the storage and before the session opens.
#[cfg(target_os = "linux")]
fn resumed(root: &Path, gateway: &Gateway, signal: &str, code: i32) -> bool {
    let mut child = command(root, gateway, "run", Format::Responses)
        .arg("Again.")
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let files = format!("/proc/{}/fd", child.id());
    let journal = |file: fs::DirEntry| {
        fs::read_link(file.path()).is_ok_and(|path| {
            path.starts_with(root.join("sessions"))
                && path.extension().is_some_and(|ext| ext == "jsonl")
        })
    };
    let start = Instant::now();
    while !fs::read_dir(&files).is_ok_and(|files| files.flatten().any(journal)) {
        assert!(start.elapsed() < LIMIT, "the journal never opened");
        assert!(child.try_wait().unwrap().is_none(), "ended too soon");
    }
    let lock = withdrawing(root);
    while !fs::read_to_string(root.join("stderr"))
        .unwrap()
        .contains(WAITING)
    {
        if child.try_wait().unwrap().is_some() {
            // The session opened before this test took the storage.
            return false;
        }
        assert!(start.elapsed() < LIMIT, "no reason for the wait");
        std::thread::sleep(Duration::from_millis(5));
    }
    let at = Instant::now();
    let kill = Command::new("kill")
        .args([signal, &child.id().to_string()])
        .status()
        .unwrap();
    assert!(kill.success());
    let status = child.wait().unwrap();
    assert!(at.elapsed() < AT_ONCE, "{:?}", at.elapsed());
    assert_eq!(status.code(), Some(code), "{status}");
    drop(lock);
    true
}

#[cfg(target_os = "linux")]
#[test]
fn a_resumed_session_waiting_for_a_withdrawal_says_so_and_stops_at_once() {
    for (signal, code) in [("-INT", 130), ("-TERM", 143)] {
        let temp = tempfile::tempdir().unwrap();
        let root = &temp.path().canonicalize().unwrap();
        let gateway = Gateway::new(vec![reply(Format::Responses, None); 21]);
        let first = command(root, &gateway, "run", Format::Responses)
            .arg("Go.")
            .output()
            .unwrap();
        assert!(first.status.success(), "{first:?}");
        assert!(
            (0..20).any(|_| resumed(root, &gateway, signal, code)),
            "the session always opened first"
        );
        // The stop is on record, so the next run starts afresh.
        let output = command(root, &gateway, "run", Format::Responses)
            .arg("Once more.")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }
}
