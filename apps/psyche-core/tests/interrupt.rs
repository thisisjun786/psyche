// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
#![cfg(unix)]

mod support;

use serde_json::{Value, json};
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

const LIMIT: Duration = Duration::from_secs(10);

fn response(item: Value) -> String {
    let event = json!({"type":"response.completed","response":{"output":[item]}});
    format!("data: {event}\n\n")
}

fn chat(interrupt: bool) {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    fs::create_dir(&work).unwrap();
    let status = Command::new("mkfifo")
        .current_dir(&work)
        .args(["ready", "release"])
        .status()
        .unwrap();
    assert!(status.success());
    let mut release = OpenOptions::new()
        .read(true)
        .write(true)
        .open(work.join("release"))
        .unwrap();

    // The shell itself announces readiness after opening the gate. A tool
    // start event alone could arrive before the worker launches the shell.
    let args = json!({"command":"exec 3<release; echo $$ > ready; read word <&3 && echo \"$word\" > finished"});
    let answer = response(json!({
        "type":"message","role":"assistant",
        "content":[{"type":"output_text","text":"Orchard checked"}]
    }));
    let gateway = support::Gateway::new(vec![
        response(json!({
            "type":"function_call","call_id":"orchard","name":"shell","arguments":args.to_string()
        })),
        answer.clone(),
        answer,
    ]);
    let mut child = support::binary()
        .current_dir(&work)
        .env("PSYCHE_HOME", root.path().join("home"))
        .env("PSYCHE_ENGINES", "none")
        .env("PSYCHE_FORMAT", "openai-responses")
        .env("ICARUS_BASE_URL", gateway.base_url())
        .env("ICARUS_API_KEY", "fixture-only")
        .args(["chat", "--session", "orchard", "--model", "fixture"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let output = BufReader::new(child.stdout.take().unwrap());
    let (tx, lines) = mpsc::channel();
    std::thread::spawn(move || {
        for line in output.lines() {
            if tx.send(line.unwrap()).is_err() {
                break;
            }
        }
    });
    let (tx, ready) = mpsc::channel();
    let path = work.join("ready");
    std::thread::spawn(move || {
        let _ = tx.send(fs::read_to_string(path));
    });

    let until = |prefix: &str| loop {
        let line = lines.recv_timeout(LIMIT).ok()?;
        if line.starts_with(prefix) {
            return Some(line);
        }
    };
    writeln!(input, "Check the orchard").unwrap();
    until("Permission requested").expect("no shell permission request");
    writeln!(input, "/yes").unwrap();
    let pid = ready
        .recv_timeout(LIMIT)
        .expect("shell did not start")
        .unwrap();
    let running = || {
        Command::new("kill")
            .args(["-0", pid.trim()])
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success()
    };
    assert!(running());
    let expected = if interrupt {
        writeln!(input, "/interrupt Count pears instead").unwrap();
        "[orchard] Tool unknown"
    } else {
        writeln!(input, "Count plums").unwrap();
        until("Error (invalid)").expect("ordinary text should be rejected while busy");
        writeln!(input, "/follow Count apples later").unwrap();
        until("Accepted ").expect("follow-up was not accepted");
        assert!(running());
        writeln!(release, "released").unwrap();
        "[orchard] Tool done"
    };
    drop(input);
    let result = until("[orchard] Tool ");
    let alive = running();
    // Unblock an uncut shell on failure so the application can reap it.
    drop(release);
    let status = child.wait().unwrap();
    assert_eq!(result.as_deref(), Some(expected));
    assert!(!alive, "shell {pid} still running after {expected}");
    assert!(status.success(), "{status}");
    let finished = work.join("finished");
    let requests = gateway.requests();
    if interrupt {
        assert!(!finished.exists());
        assert!(requests[1].to_string().contains("Count pears instead"));
    } else {
        assert_eq!(fs::read_to_string(finished).unwrap(), "released\n");
        let last = requests.last().unwrap().to_string();
        assert!(last.contains("Count apples later"));
    }
}

#[test]
fn interrupt_cuts_a_running_shell_and_redirects_the_run() {
    chat(true);
}

#[test]
fn ordinary_words_and_follow_leave_the_shell_running() {
    chat(false);
}
