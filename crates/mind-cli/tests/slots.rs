// SPDX-License-Identifier: AGPL-3.0-only
mod gateway;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    process::{Command, Stdio},
    time::Duration,
};

fn command(dir: &tempfile::TempDir, listener: &TcpListener, limit: &str) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_psyche-mind"));
    cmd.env(
        "ICARUS_BASE_URL",
        format!("http://{}", listener.local_addr().unwrap()),
    )
    .env("ICARUS_API_KEY", "synthetic")
    .env("PSYCHE_HOME", dir.path())
    .env("PSYCHE_SLOT_ROOT", dir.path().join("slots"))
    .env("PSYCHE_SLOT_LIMIT", limit)
    .env("PSYCHE_MEMORY_MODEL", "test/opus")
    .env_remove("PSYCHE_FORMAT")
    .env_remove("PSYCHE_MIND_DATABASE_URL")
    .args(["ingest", "--space", "x", "--jobs", "3", "--no-think"])
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    cmd
}

#[test]
fn invalid_limit_is_rejected_before_staging() {
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    for value in ["0", "invalid", "65", ""] {
        let out = command(&dir, &listener, value).output().unwrap();
        assert!(!out.status.success());
        let error: Value = serde_json::from_slice(&out.stderr).unwrap();
        assert!(
            error["error"]
                .as_str()
                .unwrap()
                .contains("PSYCHE_SLOT_LIMIT")
        );
        assert!(!dir.path().join("mind").exists());
    }
}

#[test]
fn third_request_waits_until_one_of_two_slots_is_released() {
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut child = command(&dir, &listener, "2").spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    for i in 1..=3 {
        let row = json!({"session":i.to_string(),"id":i.to_string(),"speaker":"Mira",
            "at":"2025-01-01T00:00:00Z","text":"Hello."});
        writeln!(stdin, "{row}").unwrap();
    }
    drop(stdin);
    let stderr = child.stderr.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines() {
            let event: Value = serde_json::from_str(&line.unwrap()).unwrap();
            if event["event"] == "slot_wait" {
                tx.send(()).unwrap();
            }
        }
    });
    let first = gateway::receive(&listener);
    let second = gateway::receive(&listener);
    rx.recv_timeout(Duration::from_secs(5))
        .expect("third request queued");
    listener.set_nonblocking(true).unwrap();
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    listener.set_nonblocking(false).unwrap();
    let empty = r#"{"claims":[]}"#;
    gateway::reply(first, empty);
    gateway::reply(gateway::receive(&listener), empty);
    gateway::reply(second, empty);
    let out = child.wait_with_output().unwrap();
    reader.join().unwrap();
    assert!(out.status.success());
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["calls"]["attempts"], 3);
}
