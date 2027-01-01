// SPDX-License-Identifier: AGPL-3.0-only
use super::*;

fn counts(mode: &str, late: u64, failed: u64) {
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut cmd = thinking_command(&dir, &listener);
    cmd.env("PSYCHE_MIND_CACHE", dir.path())
        .env("PSYCHE_EMBED_MODEL", "fixture")
        .env("FIXTURE_REPLY", mode)
        .stderr(Stdio::piped());
    let child = ingest(&mut cmd, 2, true);
    let mut answer = claim(1);
    answer["claims"][0]["about"] = json!(["Mira", "box"]);
    reply(receive(&listener), &answer.to_string());
    reply(receive(&listener), r#"{"items":[]}"#);
    reply(receive(&listener), r#"{"readings":[]}"#);
    let output = child.wait_with_output().unwrap();
    let log = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{log}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let calls = log.lines().filter(|l| l.starts_with("fixture ")).count() as u64;
    // Three neighborhood calls plus two storage batches, or seven with retries.
    assert_eq!(calls, if failed == 0 { 5 } else { 10 }, "{log}");
    assert!(
        log.contains("fixture Stored 2") && log.contains("fixture Asked 1"),
        "{log}"
    );

    let mut search = Command::new(env!("CARGO_BIN_EXE_psyche-mind"));
    search
        .env("PSYCHE_HOME", dir.path())
        .env_remove("PSYCHE_MIND_DATABASE_URL")
        .env("PSYCHE_EMBED_MODEL", "fixture")
        .env("PSYCHE_JUDGE_MODEL", "none")
        .args([
            "search",
            "--space",
            "restart",
            "--question",
            "box",
            "--now",
            "2025-01-02T00:00:00Z",
        ]);
    // Warm the persistent cache before changing the question provider.
    let warm = search.env("FIXTURE_REPLY", "ok").output().unwrap();
    assert!(warm.status.success(), "{:?}", warm.stderr);
    assert!(String::from_utf8_lossy(&warm.stderr).contains("fixture Stored 3"));
    let normal: Value = serde_json::from_slice(&warm.stdout).unwrap();
    let out = search.env("FIXTURE_REPLY", mode).output().unwrap();
    let trace = String::from_utf8(out.stderr).unwrap();
    assert!(out.status.success(), "{trace}");
    assert!(!trace.contains("fixture Stored") && trace.contains("fixture Asked 1"));
    let found: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(found["embed_late"], late);
    assert_eq!(found["embed_failed"], failed);
    assert_eq!(found["paths"].get("meaning").is_some(), failed == 0);
    assert_eq!(report["embed_late"], late * calls);
    assert_eq!(report["embed_failed"], failed * calls);
    assert_eq!(report["missing_vectors"], failed * 3);
    assert!(found["text"].as_str().unwrap().contains("box"));
    if failed == 0 {
        assert_eq!(normal["text"], found["text"]);
        assert_eq!(normal["items"], found["items"]);
    }
}

#[test]
fn failing_provider() {
    counts("fail", 0, 1);
}

#[test]
fn late_provider() {
    counts("late", 1, 0);
}

#[test]
fn working_provider() {
    counts("ok", 0, 0);
}

#[test]
fn an_explicit_person_keeps_the_speaker_after_replay() {
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let text = "Please always use metric units.";
    let row = json!({"session":"s","id":"1","speaker":"Mira","person":true,
        "at":"2025-01-01T00:00:00Z","text":text});
    let run = || {
        let mut child = command(&dir, &listener).spawn().unwrap();
        writeln!(child.stdin.take().unwrap(), "{row}").unwrap();
        child
    };
    let child = run();
    let (socket, body) = receive_body(&listener);
    let sent: Value = serde_json::from_slice(&body).unwrap();
    let form: Value =
        serde_json::from_str(sent["messages"][0]["content"][0]["text"].as_str().unwrap()).unwrap();
    let mut proposed = claim(1);
    proposed["claims"][0]["text"] = json!(text);
    reply(socket, &proposed.to_string());
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["calls"]["attempts"], 1);
    assert!(report["calls"]["by_stage"].get("check").is_none());
    assert_eq!(form["new"][0]["role"], "person");
    assert_eq!(form["new"][0]["speaker"], "Mira");
    let replay = run().wait_with_output().unwrap();
    assert!(replay.status.success());
    let report: Value = serde_json::from_slice(&replay.stdout).unwrap();
    assert_eq!(report["inserted"], 0);
    assert_eq!(report["calls"]["attempts"], 0);
    let out = Command::new(env!("CARGO_BIN_EXE_psyche-mind"))
        .env_clear()
        .env("PSYCHE_HOME", dir.path())
        .env("PSYCHE_EMBED_MODEL", "fixture")
        .args(["search", "--space", "restart", "--question", "metric"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let found: Value = serde_json::from_slice(&out.stdout).unwrap();
    // What the person asked is a fact to find, not something to volunteer.
    assert_eq!(found["opening"], "");
    let items = found["items"].as_array().unwrap();
    let asked = |hit: &Value| hit["item"]["text"] == text && hit["item"]["holder"] == "Mira";
    assert!(items.iter().any(asked), "{items:?}");
}

#[test]
fn a_speaker_label_does_not_make_a_line_the_persons_own() {
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut child = command(&dir, &listener).spawn().unwrap();
    let text = "Please always use metric units.";
    let row = json!({"session":"s","id":"1","speaker":"Mira",
        "at":"2025-01-01T00:00:00Z","text":text});
    writeln!(child.stdin.take().unwrap(), "{row}").unwrap();
    let mut proposed = claim(1);
    proposed["claims"][0]["text"] = json!(text);
    let (socket, body) = receive_body(&listener);
    let sent: Value = serde_json::from_slice(&body).unwrap();
    let form: Value =
        serde_json::from_str(sent["messages"][0]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_ne!(form["new"][0]["role"], "person");
    reply(socket, &proposed.to_string());
    drop(listener);
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["calls"]["attempts"], 1);
    assert!(report["calls"]["by_stage"].get("check").is_none());
    let out = Command::new(env!("CARGO_BIN_EXE_psyche-mind"))
        .env_clear()
        .env("PSYCHE_HOME", dir.path())
        .env("PSYCHE_EMBED_MODEL", "fixture")
        .args(["search", "--space", "restart", "--question", "metric"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let found: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(found["opening"], "");
    let items = found["items"].as_array().unwrap();
    assert!(items.iter().any(|hit| hit["item"]["text"] == text));
}

#[test]
fn answer_sends_the_exact_search_text() {
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let child = ingest(&mut command(&dir, &listener), 1, true);
    reply(receive(&listener), &claim(1).to_string());
    assert!(child.wait_with_output().unwrap().status.success());

    let query = |verb| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_psyche-mind"));
        cmd.env_clear()
            .env("PSYCHE_HOME", dir.path())
            .env("PSYCHE_EMBED_MODEL", "fixture")
            .args([verb, "--space", "restart", "--question", "box", "--now"])
            .arg("2025-01-02T00:00:00Z")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    };
    let search = query("search").output().unwrap();
    assert!(search.status.success());
    let found: Value = serde_json::from_slice(&search.stdout).unwrap();
    let text = found["text"].as_str().unwrap();
    assert!(text.contains("box"));
    let child = query("answer")
        .env(
            "ICARUS_BASE_URL",
            format!("http://{}", listener.local_addr().unwrap()),
        )
        .env("ICARUS_API_KEY", "private-test-token")
        .env("PSYCHE_ANSWER_MODEL", "test/opus")
        .spawn()
        .unwrap();
    let (socket, body) = receive_body(&listener);
    reply(socket, r#"{"answer":"Box 1."}"#);
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let sent: Value = serde_json::from_slice(&body).unwrap();
    assert!(
        sent["messages"][0]["content"][0]["text"]
            .as_str()
            .unwrap()
            .ends_with(&format!("Memories:\n{text}"))
    );
    let answered: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(answered["answer"], "Box 1.");
    assert_eq!(answered["text"], text);
    assert_eq!(answered["items"], found["items"]);
    for bytes in [out.stdout, out.stderr, body] {
        assert!(!String::from_utf8_lossy(&bytes).contains("private-test-token"));
    }
}

#[test]
fn answering_compares_one_conflict_once_and_works_without_a_reply() {
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let child = homes(&mut command(&dir, &listener), &listener);
    assert!(child.wait_with_output().unwrap().status.success());

    let query = |verb: &str, memory: bool| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_psyche-mind"));
        cmd.env_clear()
            .env("PSYCHE_HOME", dir.path())
            .env("PSYCHE_EMBED_MODEL", "fixture")
            .env(
                "ICARUS_BASE_URL",
                format!("http://{}", listener.local_addr().unwrap()),
            )
            .env("ICARUS_API_KEY", "synthetic")
            .env("PSYCHE_ANSWER_MODEL", "test/opus")
            .args([verb, "--space", "restart", "--now", "2025-06-02T00:00:00Z"])
            .args(["--question", "Where does Mira live now?"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if memory {
            cmd.env("PSYCHE_MEMORY_MODEL", "test/opus");
        }
        cmd
    };
    let text = |body: &[u8]| {
        let sent: Value = serde_json::from_slice(body).unwrap();
        let text = sent["messages"][0]["content"][0]["text"].as_str().unwrap();
        text.to_owned()
    };
    let finish = |child: Child, with: &str| -> Value {
        let (socket, body) = receive_body(&listener);
        let sent = text(&body);
        assert!(sent.contains("Memories:") && sent.contains(with), "{sent}");
        reply(socket, r#"{"answer":"Busan."}"#);
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    };
    // Searching sends nothing. It only names the pair.
    let out = query("search", true).output().unwrap();
    let found: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(found["contested"].as_array().unwrap().len(), 2, "{found}");
    assert!(
        found["text"]
            .as_str()
            .unwrap()
            .contains("most recent state")
    );
    // No memory model means no comparison, and the answer still comes.
    let plain = finish(query("answer", false).spawn().unwrap(), "Seoul");
    assert!(plain.get("compare_calls").is_none());
    // An unusable reply writes nothing. Both states reach the reader.
    let child = query("answer", true).spawn().unwrap();
    for _ in 0..2 {
        reply(receive(&listener), "{}");
    }
    let failed = finish(child, "Seoul");
    assert_eq!(failed["contested"], found["contested"]);

    // Each answer settles at most one pair.
    let mut asked = vec![];
    for _ in 0..3 {
        let child = query("answer", true).spawn().unwrap();
        let (socket, body) = receive_body(&listener);
        let pair = text(&body);
        assert!(
            pair.contains("\"fresh\"") && !asked.contains(&pair),
            "{pair}"
        );
        asked.push(pair);
        reply(
            socket,
            r#"{"answers":[{"id":0,"decision":"changed","correction":""}],"through":0,"others":"compatible"}"#,
        );
        let done = finish(child, "Busan");
        assert_eq!(done["compare_calls"]["attempts"], 1);
        if done["contested"].is_null() {
            break;
        }
    }
    let last = finish(query("answer", true).spawn().unwrap(), "Busan");
    assert!(last["contested"].is_null() && last.get("compare_calls").is_none());
    assert!(!last["text"].as_str().unwrap().contains("Seoul"), "{last}");
}
