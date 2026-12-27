// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Exercise the installed binary layout over a PTY using a local scripted gateway.
#![cfg(any(target_os = "linux", target_os = "macos"))]

#[path = "../tests/support/mod.rs"]
mod support;

use rustix::{
    fs::{Mode, OFlags, open},
    pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt},
    termios::{Winsize, tcgetattr, tcsetwinsize},
};
use serde_json::json;
use std::{
    fs::{self, File},
    io::{Read, Write},
    process::Command,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

fn reply(item: serde_json::Value) -> String {
    let event = json!({"type":"response.completed", "response":{"output":[item]}});
    format!("data: {event}\n\n")
}

#[test]
fn only_a_deliberate_choice_reaches_the_real_core_and_the_terminal_is_restored() {
    let _core = support::binary(); // Ensure the worker is installed alongside both programs.
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    fs::create_dir(&work).unwrap();
    let write = |name| {
        reply(json!({"type":"function_call","call_id":name,"name":"write",
        "arguments":json!({"path":name,"content":"approved"}).to_string()}))
    };
    let answer = |text| {
        reply(json!({"type":"message","role":"assistant",
        "content":[{"type":"output_text","text":text}]}))
    };
    let gateway = support::Gateway::new(vec![
        write("first.txt"),
        answer("First result"),
        write("second.txt"),
        answer("Second result"),
    ]);

    let mut master = File::from(openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap());
    grantpt(&master).unwrap();
    unlockpt(&master).unwrap();
    let slave = File::from(
        open(
            ptsname(&master, vec![]).unwrap(),
            OFlags::RDWR | OFlags::NOCTTY,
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
    let mut child = Command::new(env!("CARGO_BIN_EXE_psyche-terminal"))
        .env_clear()
        .current_dir(&work)
        .env("PSYCHE_HOME", root.path())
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
    let (tx, rx) = mpsc::channel();
    let mut input = master.try_clone().unwrap();
    thread::spawn(move || {
        let mut buffer = [0; 4096];
        while let Ok(n) = input.read(&mut buffer) {
            if n == 0 || tx.send(buffer[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    let mut output = Vec::new();
    let mut until = |word: &str| {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if let Some(i) = output
                .windows(word.len())
                .position(|w| w == word.as_bytes())
            {
                output.drain(..i + word.len());
                break;
            }
            output.extend(
                rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .expect(word),
            );
        }
    };
    until("terminal-test");
    master.write_all(b"First\r\t\r").unwrap();
    until("first.txt");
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
    assert_eq!(gateway.requests().len(), 4);
    master.write_all(b"\x04").unwrap();
    until("\x1b[?1049l");
    assert!(child.wait().unwrap().success());
    assert_eq!(tcgetattr(&slave).unwrap().local_modes, before);
}
