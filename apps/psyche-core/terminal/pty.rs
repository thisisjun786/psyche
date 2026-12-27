// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Exercise the installed binary layout over a PTY using a local scripted gateway.
#![cfg(any(target_os = "linux", target_os = "macos"))]

#[path = "../tests/support/mod.rs"]
mod support;

use rustix::{
    fs::{Mode, OFlags, fcntl_setfl, open},
    io::{FdFlags, fcntl_setfd},
    pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt},
    termios::{LocalModes, Winsize, tcgetattr, tcsetwinsize},
};
use serde_json::json;
use std::{
    fs::{self, File},
    io::{ErrorKind, Read, Write},
    path::Path,
    process::{Child, Command},
    thread,
    time::{Duration, Instant},
};

fn reply(item: serde_json::Value) -> String {
    let event = json!({"type":"response.completed", "response":{"output":[item]}});
    format!("data: {event}\n\n")
}

fn answer(text: &str) -> String {
    reply(json!({"type":"message","role":"assistant",
        "content":[{"type":"output_text","text":text}]}))
}

fn launch(root: &Path, gateway: &support::Gateway) -> (File, File, LocalModes, Child) {
    let _core = support::binary(); // Install the worker alongside both programs.
    fs::create_dir(root.join("work")).unwrap();
    let master = File::from(openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap());
    fcntl_setfd(&master, FdFlags::CLOEXEC).unwrap();
    fcntl_setfl(&master, OFlags::NONBLOCK).unwrap();
    grantpt(&master).unwrap();
    unlockpt(&master).unwrap();
    let slave = File::from(
        open(
            ptsname(&master, vec![]).unwrap(),
            OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .unwrap(),
    );
    tcsetwinsize(
        &slave,
        Winsize {
            ws_col: 160,
            ws_row: 18,
            ws_xpixel: 0,
            ws_ypixel: 0,
        },
    )
    .unwrap();
    let before = tcgetattr(&slave).unwrap().local_modes;
    let child = Command::new(env!("CARGO_BIN_EXE_psyche-terminal"))
        .env_clear()
        .current_dir(root.join("work"))
        .env("PSYCHE_HOME", root)
        .env("PSYCHE_FORMAT", "openai-responses")
        .env("PSYCHE_MODEL", "fixture")
        .env("PSYCHE_ENGINES", "none")
        .env("ICARUS_API_KEY", "fixture-only")
        .env("ICARUS_BASE_URL", gateway.base_url())
        .args(["--session", "terminal-test"])
        .stdin(slave.try_clone().unwrap())
        .stdout(slave.try_clone().unwrap())
        .spawn()
        .unwrap();
    (master, slave, before, child)
}

fn reader(mut input: File) -> impl FnMut(&str) {
    let mut output = Vec::new();
    move |word| {
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut buffer = [0; 4096];
        loop {
            if let Some(i) = output
                .windows(word.len())
                .position(|w| w == word.as_bytes())
            {
                output.drain(..i + word.len());
                return;
            }
            assert!(Instant::now() < deadline, "Waiting for {word}");
            match input.read(&mut buffer) {
                Ok(0) => panic!("Terminal closed before {word}"),
                Ok(n) => output.extend_from_slice(&buffer[..n]),
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5))
                }
                Err(e) => panic!("Reading terminal before {word}: {e}"),
            }
        }
    }
}

#[test]
fn losing_the_terminal_exits_even_without_a_hangup_signal() {
    let root = tempfile::tempdir().unwrap();
    let gateway = support::Gateway::new(vec![]);
    let (master, _slave, _, mut child) = launch(root.path(), &gateway);
    reader(master)("terminal-test"); // Dropping the only master disconnects the terminal.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert_eq!(status.code(), Some(1));
            break;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("Terminal client kept running after disconnect");
        }
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn only_a_deliberate_choice_reaches_the_real_core_and_the_terminal_is_restored() {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    let write = |name| {
        reply(json!({"type":"function_call","call_id":name,"name":"write",
        "arguments":json!({"path":name,"content":"approved"}).to_string()}))
    };
    let gateway = support::Gateway::new(vec![
        write("first.txt"),
        answer("First result"),
        write("second.txt"),
        answer("Second result"),
        write("third.txt"),
        answer("Third result"),
    ]);

    let (mut master, slave, before, mut child) = launch(root.path(), &gateway);
    let mut until = reader(master.try_clone().unwrap());
    until("terminal-test");
    master.write_all(b"First\r\t\r").unwrap();
    until("first.txt");
    until("Waiting for keys to be released");
    master.write_all(b"\t\r").unwrap();
    until("Tab to choose");
    master.write_all(b"\r").unwrap();
    until("First result");
    until("terminal-test");
    assert!(!work.join("first.txt").exists());
    master.write_all(b"Second\r").unwrap();
    until("second.txt");
    until("Tab to choose");
    master.write_all(b"\t\r").unwrap();
    until("Second result");
    until("terminal-test");
    assert_eq!(
        fs::read_to_string(work.join("second.txt")).unwrap(),
        "approved"
    );

    master.write_all(b"Third\r").unwrap();
    until("third.txt");
    until("Tab to choose");
    master.write_all(b"r").unwrap();
    until("Refusal reason");
    master.write_all(b"private review pending\r").unwrap();
    until("Refusal reason received.");
    until("Third result");
    until("terminal-test");
    assert!(!work.join("third.txt").exists());
    let requests = gateway.requests();
    assert_eq!(requests.len(), 6);
    assert!(requests[1].to_string().contains("Permission denied."));
    assert!(requests[5].to_string().contains("Permission denied."));
    assert!(!requests[5].to_string().contains("private review pending"));
    master.write_all(b"\x04").unwrap();
    until("\x1b[?1049l");
    assert!(child.wait().unwrap().success());
    assert_eq!(tcgetattr(&slave).unwrap().local_modes, before);
}

#[test]
fn undo_by_exact_edit_preserves_surrounding_text_and_requires_approval() {
    let root = tempfile::tempdir().unwrap();
    let arguments = json!({
        "path":"notes.txt", "edits":[{"oldText":"draft","newText":"original"}]
    })
    .to_string();
    let undo = |id: &str| {
        reply(json!({"type":"function_call","call_id":id,"name":"edit","arguments":arguments}))
    };
    let gateway = support::Gateway::new(vec![
        undo("first"),
        answer("First result"),
        undo("second"),
        answer("Second result"),
        undo("stale"),
        answer("Stale result"),
    ]);
    let (mut master, slave, before, mut child) = launch(root.path(), &gateway);
    let mut until = reader(master.try_clone().unwrap());
    until("terminal-test");
    let path = root.path().join("work/notes.txt");
    let edited = "Title\nStatus: draft\nKeep this line.\n";
    let newer = "Title\nStatus: revised\nKeep this line.\n";
    let original = "Title\nStatus: original\nKeep this line.\n";
    for (prompt, keys, result, expected) in [
        ("Undo", "\r", "First result", edited),
        ("Undo again", "\t\r", "Second result", original),
        ("Undo stale", "\t\r", "Stale result", newer),
    ] {
        fs::write(&path, edited).unwrap();
        write!(master, "{prompt}\r").unwrap();
        until(r#"File: "notes.txt""#);
        until(r#"Lose: "draft""#);
        until(r#"Replace with: "original""#);
        until(&arguments);
        until("Tab to choose");
        assert_eq!(fs::read_to_string(&path).unwrap(), edited);
        if expected == newer {
            // The user saved a different version while the question was open.
            fs::write(&path, newer).unwrap();
        }
        master.write_all(keys.as_bytes()).unwrap();
        until(result);
        until("terminal-test");
        assert_eq!(fs::read_to_string(&path).unwrap(), expected);
    }
    assert!(
        gateway.requests()[1]
            .to_string()
            .contains("Permission denied.")
    );
    master.write_all(b"\x04").unwrap();
    until("\x1b[?1049l");
    assert!(child.wait().unwrap().success());
    assert_eq!(tcgetattr(&slave).unwrap().local_modes, before);
}
