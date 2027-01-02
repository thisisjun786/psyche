// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use std::{fs::File, io::Write, net::TcpListener, process::Command, time::Duration};
#[path = "../../tests/gateway/mod.rs"]
mod gateway;

const OPUS: &str = "test/opus";

#[test]
fn an_explicit_format_wins_and_an_unknown_model_needs_one() {
    let pick = |model, chosen: Option<&str>| format(model, chosen.map(std::ffi::OsStr::new)).ok();
    assert_eq!(pick("test/Opus", None), Some(Format::Messages));
    assert_eq!(pick("test/astra", None), Some(Format::Responses));
    assert_eq!(
        pick("test/opus", Some("openai-responses")),
        Some(Format::Responses)
    );
    assert_eq!(
        pick("other", Some("anthropic-messages")),
        Some(Format::Messages)
    );
    assert_eq!(pick("other", None), None);
    assert_eq!(pick("test/opus", Some("unknown")), None);
}

#[tokio::test]
async fn only_the_active_send_can_exceed_the_limit() {
    // Run the client in a child so gateway settings never leak to other tests.
    if env::var_os("MIND_TEST_CHILD").is_none() {
        let dir = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let child = Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "client::tests::only_the_active_send_can_exceed_the_limit",
                "--nocapture",
            ])
            .env("MIND_TEST_CHILD", "1")
            .env(
                "ICARUS_BASE_URL",
                format!("http://{}", listener.local_addr().unwrap()),
            )
            .env("ICARUS_API_KEY", "synthetic")
            .env("PSYCHE_MEMORY_MODEL", OPUS)
            .env("PSYCHE_SLOT_ROOT", dir.path())
            .env_remove("PSYCHE_FORMAT")
            .env_remove("PSYCHE_SLOT_LIMIT")
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut stalled = gateway::receive(&listener);
        write!(
            stalled,
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n"
        )
        .unwrap();
        gateway::reply(gateway::receive(&listener), "{}");
        let out = child.wait_with_output().unwrap();
        let log = String::from_utf8(out.stderr).unwrap();
        assert!(out.status.success(), "{log}");
        let events: Vec<Value> = log
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(events[0]["event"], "slot_wait");
        assert_eq!(events[0]["limit"], 8);
        let events = &events[1..];
        assert_eq!(events[0]["outcome"], "over_limit");
        assert_eq!(events[1]["outcome"], "answer");
        assert!(
            events[1]["sent_ms"].as_u64().unwrap()
                >= events[0]["ended_ms"].as_u64().unwrap() + 5000
        );
        return;
    }

    let client = Client::memory("test", Arc::new(Semaphore::new(1))).unwrap();
    let root = std::path::PathBuf::from(env::var_os("PSYCHE_SLOT_ROOT").unwrap())
        .join(OPUS.replace('/', "_"));
    std::fs::create_dir_all(&root).unwrap();
    let locks: Vec<_> = (0..8)
        .map(|i| {
            let file = File::create(root.join(i.to_string())).unwrap();
            file.lock().unwrap();
            file
        })
        .collect();
    let run = Private {
        attempt_ms: None,
        call: None,
        thinking: None,
        max_output: None,
        owner: Owner::new("mind", "test", "cli").unwrap(),
        model: OPUS.into(),
        label: "test".into(),
        lane: Lane("test".into()),
        effort: String::new(),
        looks: vec![],
        files: vec![],
        instructions: "Return JSON.".into(),
        input: "test".into(),
        shape: Shape {
            name: "test".into(),
            schema: Json(r#"{"type":"object"}"#.into()),
            tries: 1,
        },
        urgency: Urgency::Idle,
        limits: Limits {
            turns: 1,
            retries: 0,
            deaths: 0,
            all_deaths: 0,
            ms: 1000,
        },
    };
    tokio::time::pause();
    let mut result = std::pin::pin!(client.validated("form", &run, Instant::now(), Some));
    assert!(futures_util::poll!(&mut result).is_pending());
    tokio::time::advance(Duration::from_secs(2)).await;
    assert!(futures_util::poll!(&mut result).is_pending());
    drop(locks);
    tokio::time::resume();
    assert!(
        tokio::time::timeout(Duration::from_secs(10), result)
            .await
            .unwrap()
            .is_some()
    );
    let calls = client.report();
    assert_eq!(calls["attempts"], 2);
    assert_eq!(calls["over_limit"], 1);
    assert_eq!(calls["not_received"], 0);
}
