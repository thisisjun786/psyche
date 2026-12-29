// SPDX-License-Identifier: AGPL-3.0-only
//! Interrupt the real executable after each durable step, while its next
//! HTTP request is waiting for a reply. No timing sleeps or live credentials.
#![cfg(unix)]
mod gateway;
use gateway::{receive, receive_body, reply};
use serde_json::{Value, json};
use std::{
    io::Write,
    net::{TcpListener, TcpStream},
    process::{Child, Command, Stdio},
};

type Draw = (usize, TcpStream);

#[cfg(feature = "test-embed")]
mod embeddings;

fn draw(listener: &TcpListener) -> Draw {
    let (socket, body) = receive_body(listener);
    // Each session has a local line 1. The box number identifies its source.
    let body = std::str::from_utf8(&body).unwrap();
    let (_, text) = body.split_once("I own box ").expect("draw input");
    let (id, _) = text.split_once('.').unwrap();
    (id.parse().unwrap(), socket)
}

fn refill(listener: &TcpListener) -> (usize, Draw, Draw) {
    let held = draw(listener);
    let (id, ready) = draw(listener);
    reply(ready, &claim(id).to_string());
    // A batch barrier would stall here while the first socket is unanswered.
    let next = draw(listener);
    let mut ids = [held.0, id, next.0];
    ids.sort_unstable();
    assert_eq!(ids, [1, 2, 3]);
    (id, held, next)
}

fn ingest(cmd: &mut Command, count: usize, same_session: bool) -> Child {
    let mut child = cmd.spawn().unwrap();
    let mut input = child.stdin.take().unwrap();
    for i in 1..=count {
        let session = if same_session { 1 } else { i };
        let row = json!({"session":session.to_string(),"id":i.to_string(),"speaker":"Mira",
            "at":"2025-01-01T00:00:00Z","text":format!("I own box {i}.")});
        writeln!(input, "{row}").unwrap();
    }
    child
}

fn command(dir: &tempfile::TempDir, listener: &TcpListener) -> Command {
    let mut cmd = thinking_command(dir, listener);
    cmd.arg("--no-think");
    cmd
}

fn thinking_command(dir: &tempfile::TempDir, listener: &TcpListener) -> Command {
    with_jobs(dir, listener, "1")
}

fn with_jobs(dir: &tempfile::TempDir, listener: &TcpListener, jobs: &str) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_psyche-mind"));
    cmd.env(
        "ICARUS_BASE_URL",
        format!("http://{}", listener.local_addr().unwrap()),
    )
    .env("ICARUS_API_KEY", "synthetic")
    .env_remove("PSYCHE_SLOT_ROOT")
    .env_remove("PSYCHE_SLOT_LIMIT")
    .env_remove("PSYCHE_MIND_DATABASE_URL")
    .env_remove("PSYCHE_MIND_CACHE")
    .env("PSYCHE_HOME", dir.path())
    .env("PSYCHE_MEMORY_MODEL", "test/opus")
    .env_remove("PSYCHE_FORMAT")
    .args(["ingest", "--space", "restart", "--jobs", jobs])
    .stdin(Stdio::piped())
    .stdout(Stdio::piped());
    cmd
}

#[test]
fn independent_draws_refill_and_commit_in_reply_arrival_order() {
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut cmd = with_jobs(&dir, &listener, "2");
    cmd.arg("--no-think").stderr(Stdio::piped());
    let child = ingest(&mut cmd, 4, false);
    let (first, held, (second, socket)) = refill(&listener);
    reply(socket, &claim(second).to_string());
    let last = draw(&listener);
    assert_eq!(last.0, 4);
    // Only the first two replies have a subsequent request as a commit barrier.
    let remaining = [held.0.to_string(), last.0.to_string()];
    for (id, socket) in [held, last] {
        reply(socket, &claim(id).to_string());
    }
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let d: Value = serde_json::from_slice(&out.stdout).unwrap();
    let coverage = d["coverage"].as_array().unwrap();
    assert_eq!(coverage.len(), 4);
    assert_eq!(coverage[0]["sources"], json!([first.to_string()]));
    assert_eq!(coverage[1]["sources"], json!([second.to_string()]));
    for id in remaining {
        assert!(coverage[2..].iter().any(|c| c["sources"] == json!([id])));
    }
    assert_eq!(d["calls"]["attempts"], 4);
    assert_eq!(d["vectors"], false);
    assert_eq!(d["embed_late"], 0);
    assert_eq!(d["embed_failed"], 0);
    assert_eq!(d["missing_vectors"], 8);
    assert_eq!(d["calls"]["by_stage"]["form"]["new"], 40);
    assert_eq!(d["calls"]["by_stage"]["form"]["answered"], 8);
    let last: Value = serde_json::from_str(
        std::str::from_utf8(&out.stderr)
            .unwrap()
            .lines()
            .last()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(last["stage"], "done");
    assert_eq!(last["steps_done"], 4);
    assert_eq!(last["requests"], 4);
}

#[test]
fn sigkill_with_two_draws_in_flight_resumes_each_claim_exactly_once() {
    use sha2::{Digest, Sha256};
    use std::os::unix::process::ExitStatusExt;

    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut cmd = with_jobs(&dir, &listener, "2");
    cmd.arg("--no-think").stderr(Stdio::piped());
    let mut child = ingest(&mut cmd, 3, false);
    let (committed, held, next) = refill(&listener);
    let mut pending = [held.0, next.0];
    child.kill().unwrap();
    assert_eq!(child.wait().unwrap().signal(), Some(9));
    drop((held, next));

    let child = ingest(&mut cmd, 0, false);
    let draws = [draw(&listener), draw(&listener)];
    let mut resumed = [draws[0].0, draws[1].0];
    pending.sort_unstable();
    resumed.sort_unstable();
    assert_eq!(resumed, pending);
    drop(listener);
    for (id, socket) in draws {
        reply(socket, &claim(id).to_string());
    }
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{:?}", out.stdout);
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(result["calls"]["attempts"], 2);
    assert_eq!(result["stats"]["pending"], 0);
    assert_eq!(result["stats"]["steps"], 3);
    assert_eq!(result["stats"]["claims"], 3);

    let out = ingest(&mut cmd, 3, false).wait_with_output().unwrap();
    assert!(out.status.success());
    let replay: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(replay["inserted"], 0);
    assert_eq!(replay["calls"]["attempts"], 0);

    // Counts alone could hide one duplicated source and one missing source.
    let space = format!("{:x}", Sha256::digest(b"restart"));
    let path = dir.path().join("mind").join(space).join("ledger.sqlite");
    let db = rusqlite::Connection::open(path).unwrap();
    let mut ids = db
        .prepare(
            "SELECT json_extract(body,'$.evidence[0].line.id')
             FROM entries WHERE body IS NOT NULL ORDER BY seq",
        )
        .unwrap()
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(ids[0], committed.to_string());
    ids.sort_unstable();
    assert_eq!(ids, ["1", "2", "3"]);
}

#[test]
fn failed_concept_stays_pending_and_reading_runs_after_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut cmd = thinking_command(&dir, &listener);
    let text = "Mira is also known as Mimi.";
    let mut child = cmd.spawn().unwrap();
    let row = json!({"session":"1","id":"1","speaker":"Mira",
        "at":"2025-01-01T00:00:00Z","text":text});
    writeln!(child.stdin.take().unwrap(), "{row}").unwrap();
    let mut first = claim(1);
    first["claims"][0]["text"] = json!(text);
    first["claims"][0]["about"] = json!(["Mira", "Mimi"]);
    reply(receive(&listener), &first.to_string());
    for text in ["{}", "{}"] {
        reply(receive(&listener), text);
    }
    let out = child.wait_with_output().unwrap();
    assert!(!out.status.success());
    let d: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(d["pending"]["thought"].as_array().unwrap().len(), 1);
    assert_eq!(d["thought"]["concept"]["asked"], 1);
    assert_eq!(d["stats"]["claims"], 1);
    assert_eq!(d["calls"]["failed"], 2);
    assert_eq!(d["calls"]["retries"], 1);
    let child = ingest(&mut cmd, 0, false);
    reply(receive(&listener), r#"{"items":[]}"#);
    reply(receive(&listener), r#"{"readings":[]}"#);
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let d: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(d["calls"]["attempts"], 2);
    assert_eq!(d["thought"]["reading"]["asked"], 1);
    assert_eq!(d["stats"]["steps"], 1);
    assert_eq!(d["pending"]["thought"], json!([]));
}

fn claim(i: usize) -> Value {
    let text = format!("I own box {i}.");
    json!({"claims":[{"line":1,"text":text,"holder":"Mira","kind":"fact"}]})
}

#[test]
fn twenty_kills_preserve_each_claim_exactly_once() {
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut cmd = command(&dir, &listener);
    for i in 1..=21 {
        let mut child = ingest(&mut cmd, 21, false);
        reply(receive(&listener), &claim(i).to_string());
        if i < 21 {
            let _in_flight = receive(&listener);
            child.kill().unwrap();
            assert!(!child.wait().unwrap().success());
        } else {
            let output = child.wait_with_output().unwrap();
            assert!(output.status.success(), "{:?}", output.stdout);
        }
    }
    let output = ingest(&mut cmd, 21, false).wait_with_output().unwrap();
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["stats"]["pending"], 0);
    assert_eq!(result["stats"]["sources"], 21);
    assert_eq!(result["stats"]["steps"], 21);
    assert_eq!(result["stats"]["claims"], 21);
    assert_eq!(result["calls"]["attempts"], 0);
}

#[test]
fn withdrawing_one_line_after_a_single_draw_preserves_its_neighbor() {
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut cmd = command(&dir, &listener);
    let child = ingest(&mut cmd, 2, true);
    let mut draw = claim(1);
    draw["claims"][0]["text"] = json!("Mira owns box 1.");
    let mut certain = claim(2);
    certain["claims"][0]["line"] = json!(2);
    draw["claims"]
        .as_array_mut()
        .unwrap()
        .push(certain["claims"][0].take());
    reply(receive(&listener), &draw.to_string());
    drop(listener);
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["calls"]["attempts"], 1);
    assert_eq!(report["stats"]["claims"], 2);
    let forget = Command::new(env!("CARGO_BIN_EXE_psyche-mind"))
        .env("PSYCHE_HOME", dir.path())
        .env_remove("PSYCHE_MIND_DATABASE_URL")
        .args(["forget", "--space", "restart", "--id", "1"])
        .output()
        .unwrap();
    assert!(forget.status.success());
    let report: Value = serde_json::from_slice(&forget.stdout).unwrap();
    assert_eq!(report["withdrawn"], 2);
    let out = ingest(&mut cmd, 2, true).wait_with_output().unwrap();
    assert!(out.status.success());
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["calls"]["attempts"], 0);
    assert_eq!(report["stats"]["sources"], 1);
    assert_eq!(report["stats"]["claims"], 1);
}

#[test]
fn missing_reply_retries_then_empty_reply_leaves_work_pending() {
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_psyche-mind"));
    let address = format!("http://{}", listener.local_addr().unwrap());
    cmd.env("ICARUS_BASE_URL", &address)
        .env("ICARUS_API_KEY", "synthetic")
        .env("PSYCHE_SLOT_ROOT", dir.path().join("slots"))
        .env_remove("PSYCHE_MIND_DATABASE_URL")
        .env("PSYCHE_HOME", dir.path())
        .env("PSYCHE_MEMORY_MODEL", "test/opus")
        .env_remove("PSYCHE_FORMAT")
        .args(["ingest", "--space", "empty", "--no-think", "--jobs", "1"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // All 21 sources belong to one failed step.
    let child = ingest(&mut cmd, 21, true);
    let mut first = receive(&listener);
    let slot = std::fs::File::open(dir.path().join("slots/test_opus/0")).unwrap();
    assert!(matches!(
        slot.try_lock(),
        Err(std::fs::TryLockError::WouldBlock)
    ));
    write!(
        first,
        "HTTP/1.1 503 Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    drop(first);
    reply(receive(&listener), "");
    reply(receive(&listener), "");
    let output = child.wait_with_output().unwrap();
    slot.try_lock().unwrap();
    assert!(!output.status.success());
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    let calls = &result["calls"];
    assert_eq!(calls["attempts"], 3);
    assert_eq!(calls["not_received"], 1);
    assert_eq!(calls["empty"], 2);
    assert_eq!(calls["retries"], 2);
    assert_eq!(calls["by_stage"]["form"]["attempts"], 3);
    let events = std::str::from_utf8(&output.stderr)
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str::<Value>(s).unwrap())
        .collect::<Vec<_>>();
    let last = events
        .iter()
        .rev()
        .find(|v| v["event"] == "progress")
        .unwrap();
    assert_eq!(last["stage"], "pending");
    assert_eq!(last["requests"], 3);
    assert_eq!(last["steps_done"], 0);
    assert_eq!(last["claims"], 0);
    assert!(last["elapsed_ms"].as_u64().unwrap() >= 5000);
    assert_eq!(result["stats"]["pending"], 21);
    for bytes in [output.stdout, output.stderr] {
        let log = String::from_utf8(bytes).unwrap();
        assert!(!log.contains("synthetic") && !log.contains(&address));
    }
}

#[test]
fn empty_ingest_resumes_only_the_failed_draw() {
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut cmd = command(&dir, &listener);
    let child = ingest(&mut cmd, 5, false);
    let send = |answer: Value| reply(receive(&listener), &answer.to_string());
    send(claim(1));
    send(json!({}));
    send(json!({}));
    send(claim(3));
    send(claim(4));
    let mut mixed = claim(5);
    mixed["claims"].as_array_mut().unwrap().push(json!({
        "line":99,"text":"No such line.","holder":"Mira","kind":"fact"
    }));
    send(mixed);
    let out = child.wait_with_output().unwrap();
    assert!(!out.status.success());
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["pending"]["extraction"], json!([["2"]]));
    assert_eq!(report["calls"]["attempts"], 6);
    assert_eq!(report["calls"]["retries"], 1);
    assert_eq!(report["stats"]["claims"], 4);
    assert_eq!(report["stats"]["pending"], 1);
    assert_eq!(report["coverage"].as_array().unwrap().len(), 4);
    for (index, id) in ["1", "3", "4", "5"].iter().enumerate() {
        assert_eq!(report["coverage"][index]["sources"], json!([id]));
        assert_eq!(report["coverage"][index]["undrawn"], json!([]));
        assert_eq!(report["coverage"][index]["unreviewed"], json!([]));
    }
    assert_eq!(report["coverage"][3]["dropped"][0]["item"], 1);
    let child = ingest(&mut cmd, 0, false);
    send(claim(2));
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{:?}", output.stdout);
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["inserted"], 0);
    assert_eq!(result["pending"], json!({"extraction":[],"thought":[]}));
    assert_eq!(result["coverage"].as_array().unwrap().len(), 1);
    assert_eq!(result["coverage"][0]["sources"], json!(["2"]));
    assert_eq!(result["calls"]["attempts"], 1);
    assert_eq!(result["stats"]["pending"], 0);
    assert_eq!(result["stats"]["steps"], 5);
    assert_eq!(result["stats"]["claims"], 5);
}

fn homes(cmd: &mut Command, listener: &TcpListener) -> Child {
    let mut child = cmd.spawn().unwrap();
    let mut input = child.stdin.take().unwrap();
    let homes = [
        ("1", "2025-01-10", "Seoul"),
        ("2", "2025-02-10", "Oslo"),
        ("3", "2025-05-10", "Busan"),
    ];
    for (id, day, city) in homes {
        let row = json!({"session":id,"id":id,"speaker":"Mira","at":format!("{day}T00:00:00Z"),
            "text":format!("I live quietly at the harbour in {city}.")});
        writeln!(input, "{row}").unwrap();
    }
    drop(input);
    for (_, day, city) in homes {
        let text = format!("Mira lives quietly at the harbour in {city}.");
        let claim = json!({"line":1,"text":text,"holder":"Mira","kind":"fact","from":day});
        reply(receive(listener), &json!({"claims":[claim]}).to_string());
    }
    child
}

#[test]
fn storing_sessions_by_default_asks_only_for_extraction() {
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let child = homes(&mut thinking_command(&dir, &listener), &listener);
    // Any further request would now be refused and leave pending work.
    drop(listener);
    let out = child.wait_with_output().unwrap();
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(out.status.success(), "{report}");
    assert_eq!(report["calls"]["attempts"], 3);
    assert_eq!(report["calls"]["by_stage"]["form"]["attempts"], 3);
    assert_eq!(report["thought"]["duplicate"]["asked"], 0);
    assert_eq!(report["thought"]["reading"]["asked"], 0);
    assert!(report["thought"].get("period").is_none());
}

#[test]
fn storing_can_compare_statements_on_request() {
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut cmd = thinking_command(&dir, &listener);
    cmd.arg("--compare");
    let child = homes(&mut cmd, &listener);
    let (socket, body) = receive_body(&listener);
    assert!(String::from_utf8_lossy(&body).contains("old/fresh pair"));
    let sent: Value = serde_json::from_slice(&body).unwrap();
    let input = sent["messages"][0]["content"][0]["text"].as_str().unwrap();
    let pairs: Vec<Value> = serde_json::from_str(input).unwrap();
    let through = &pairs.last().unwrap()["id"];
    let answer = json!({"answers":[],"through":through,"others":"compatible"});
    reply(socket, &answer.to_string());
    let out = child.wait_with_output().unwrap();
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(out.status.success(), "{report}");
    assert_eq!(report["thought"]["period"]["asked"], 1);
}
