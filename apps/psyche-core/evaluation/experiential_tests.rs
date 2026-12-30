// SPDX-License-Identifier: AGPL-3.0-only
//! The whole RIYA path against a provider on this computer. No test reads a
//! real key or contacts another host.
use crate::{
    experiential::*,
    runner::{Call, Route, invoke, wait},
};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    thread::JoinHandle,
    time::Duration,
};

const KEY: &str = "test-only-credential";

/// Answers one connection per reply and returns the requests it read.
struct Provider {
    base: String,
    requests: JoinHandle<Vec<(String, Value)>>,
}

impl Provider {
    fn new(replies: Vec<String>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}/v1", listener.local_addr().unwrap());
        let requests = std::thread::spawn(move || {
            replies
                .iter()
                .map(|reply| {
                    let (mut peer, _) = listener.accept().unwrap();
                    let request = read(&peer);
                    peer.write_all(reply.as_bytes()).unwrap();
                    request
                })
                .collect()
        });
        Self { base, requests }
    }

    fn client(&self) -> Result<Client, Failure> {
        Client::at(&self.base, KEY.into())
    }

    /// Waits until every reply was used.
    fn requests(self) -> Vec<(String, Value)> {
        self.requests.join().unwrap()
    }
}

fn read(peer: &TcpStream) -> (String, Value) {
    peer.set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut peer = BufReader::new(peer);
    let mut head = String::new();
    while !head.ends_with("\r\n\r\n") {
        assert!(peer.read_line(&mut head).unwrap() > 0);
    }
    let length = head
        .lines()
        .filter_map(|line| line.split_once(": "))
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .map(|(_, size)| size.parse().unwrap())
        .unwrap();
    let mut body = vec![0; length];
    peer.read_exact(&mut body).unwrap();
    (head, serde_json::from_slice(&body).unwrap())
}

fn failed(status: u16) -> String {
    format!(
        "HTTP/1.1 {status} X\r\nLocation: http://127.0.0.1:9/\r\nConnection: close\r\n\r\nprivate {KEY}"
    )
}

fn stream(events: &[Value]) -> String {
    let events: String = events.iter().map(|e| format!("data: {e}\n\n")).collect();
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{events}"
    )
}

fn part(delta: Value, finish: Option<&str>) -> Value {
    json!({"model": MODEL, "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]})
}

fn ended(events: &[Value]) -> String {
    stream(events) + "data: [DONE]\n\n"
}

fn answer(content: &str) -> String {
    ended(&[
        part(json!({"reasoning_content": "private reasoning"}), None),
        part(json!({"content": content}), None),
        part(json!({}), Some("stop")),
        json!({"model": MODEL, "choices": [], "usage":
            {"prompt_tokens": 20, "completion_tokens": 9, "total_tokens": 29}}),
    ])
}

fn ask(reply: String) -> Result<Completion, Failure> {
    let provider = Provider::new(vec![reply]);
    let result = provider.client().unwrap().complete("s", "u", MAX_OUTPUT);
    assert_eq!(provider.requests().len(), 1);
    result
}

fn call(stage: &'static str, replies: Vec<String>) -> (Option<Value>, Value, Vec<(String, Value)>) {
    let provider = Provider::new(replies);
    let mut calls: Vec<Call> = vec![];
    let answer = invoke(
        Route::Riya(&provider.client()),
        stage,
        "private instructions",
        json!("사용자 질문"),
        &mut calls,
    );
    let mut receipt = serde_json::to_value(&calls).unwrap();
    assert_eq!(receipt.as_array().unwrap().len(), 1);
    assert!(!receipt.to_string().contains(KEY));
    assert!(receipt[0]["elapsed_ms"].is_u64());
    receipt[0].as_object_mut().unwrap().remove("elapsed_ms");
    (answer, receipt[0].take(), provider.requests())
}

#[test]
fn the_pinned_request_and_its_receipt_pass_through_riya() {
    for (stage, max_tokens, model) in [
        ("deduce", 2048, None),
        ("stage1", 2048, Some(MODEL)),
        ("store", 32_768, Some(MODEL)),
    ] {
        let reply = answer("```json\n{\"answer\":1}\n```");
        let (found, receipt, requests) = call(stage, vec![reply]);
        assert_eq!(found, Some(json!({"answer": 1})));
        let mut expected = json!({"stage": stage, "tokens": 29, "retries": 0, "status": "ok"});
        if let Some(model) = model {
            expected["model"] = json!(model);
        }
        assert_eq!(receipt, expected);
        let [(head, body)] = requests.as_slice() else {
            panic!("one request")
        };
        assert!(head.starts_with("POST /v1/chat/completions HTTP/1.1\r\n"));
        assert!(head.contains(&format!("authorization: Bearer {KEY}\r\n")));
        assert_eq!(
            body,
            &json!({
                "model": "deepseek-flash-latest",
                "reasoning_effort": "high",
                "max_tokens": max_tokens,
                "stream": true,
                "stream_options": {"include_usage": true},
                "messages": [
                    {"role": "system", "content": "private instructions"},
                    {"role": "user", "content": "사용자 질문"},
                ],
            })
        );
    }
}

#[test]
fn a_transient_failure_is_retried_and_leaves_the_total_unknown() {
    let (found, receipt, requests) = call("apply", vec![failed(503), answer("{}")]);
    assert_eq!(found, Some(json!({})));
    assert_eq!(
        receipt,
        json!({"stage": "apply", "tokens": null, "retries": 1, "status": "ok"})
    );
    assert_eq!(requests[0].1, requests[1].1);
    let (found, receipt, _) = call("apply", vec![failed(429), failed(429)]);
    assert_eq!(found, None);
    assert_eq!(
        receipt,
        json!({"stage": "apply", "tokens": null, "retries": 1, "status": "transient"})
    );
}

#[test]
fn paired_suites_back_off_three_times() {
    let pauses = |stage| [0, 1, 2, 3].map(|n| wait(stage, n).map(|d| d.as_secs()));
    for stage in ["stage1", "store"] {
        assert_eq!(pauses(stage), [Some(4), Some(8), Some(16), None]);
    }
    assert_eq!(pauses("deduce"), [Some(0), None, None, None]);
}

#[test]
fn a_missing_key_is_a_configuration_failure() {
    let mut calls = vec![];
    let client = Client::open(Err(Failure::Configuration));
    let found: Option<Value> = invoke(Route::Riya(&client), "stage1", "", json!({}), &mut calls);
    assert_eq!(found, None);
    let receipt = serde_json::to_value(&calls).unwrap();
    assert_eq!(receipt[0]["status"], "configuration");
    assert_eq!(receipt[0]["retries"], 0);
}

#[test]
fn only_temporary_failures_allow_a_retry() {
    for status in [301, 307, 400, 401, 403, 408, 429, 500, 501, 502, 503, 504] {
        let expected = if matches!(status, 408 | 429 | 500 | 502 | 503 | 504) {
            Failure::Transient
        } else {
            Failure::Failed
        };
        assert_eq!(ask(failed(status)), Err(expected), "{status}");
    }
    // The connection broke before the answer was complete.
    let half = part(json!({"content": "{"}), None);
    assert_eq!(ask(stream(&[half])), Err(Failure::Transient));
    assert_eq!(ask(String::new()), Err(Failure::Transient));
}

#[test]
fn a_finished_but_unusable_answer_is_not_sent_again() {
    let large = " ".repeat(1024 * 1024 + 1);
    let mut other = part(json!({"content": "{}"}), Some("stop"));
    other["model"] = json!("other");
    for reply in [
        ended(&[part(json!({"content": "{}"}), Some("length"))]),
        ended(&[part(json!({"content": large}), Some("stop"))]),
        ended(&[json!({"choices": "private error"})]),
        ended(&[other]),
    ] {
        assert_eq!(ask(reply), Err(Failure::Failed));
    }
}

#[test]
fn an_unnamed_model_cannot_enter_a_paired_suite() {
    let reply = || {
        let choice = json!({"index": 0, "delta": {"content": "{}"}, "finish_reason": "stop"});
        ended(&[json!({"choices": [choice]})])
    };
    let (found, receipt, _) = call("stage1", vec![reply()]);
    assert_eq!(
        (found, &receipt["status"]),
        (None, &json!("adapter_failed"))
    );
    let (found, receipt, _) = call("deduce", vec![reply()]);
    assert_eq!((found, &receipt["status"]), (Some(json!({})), &json!("ok")));
    assert!(receipt["tokens"].is_null());
}

#[test]
fn a_json_answer_cannot_reflect_the_key() {
    let escaped = json!({"answer": [KEY]})
        .to_string()
        .replace("test", "\\u0074est");
    let name = json!({KEY: 1}).to_string().replace("test", "\\u0074est");
    for content in [
        escaped.clone(),
        name,
        format!("```json\u{a0}{escaped}\u{2003}```"),
    ] {
        assert_eq!(ask(answer(&content)), Err(Failure::Failed));
    }
}

#[test]
fn content_that_cannot_be_inspected_keeps_only_its_usage() {
    let hidden = json!(KEY).to_string().replace("test", "\\u0074est");
    let repeated = format!(r#"{{"answer":{hidden},"answer":null,"sources":[]}}"#);
    let echo = format!("echo {KEY}");
    for content in ["", "unparseable", &echo, "{} {}", &repeated] {
        let done = ask(answer(content)).unwrap();
        assert_eq!((done.content.as_str(), done.tokens), ("", Some(29)));
    }
    let content = r#"{"n":[1,-2,3.5e3,true,null],"a":{"n":"x"}}"#;
    assert_eq!(ask(answer(content)).unwrap().content, content);
}

#[test]
fn only_the_matching_provider_supplies_a_key() {
    let settings = format!(
        "providers:\n  other:\n    api: x\n  experiential:\n    baseUrl: {BASE}\n    apiKey: {KEY}\n    models: []\n"
    );
    assert_eq!(key_in(&settings).as_deref(), Ok(KEY));
    let slash = settings.replace(BASE, &format!("{BASE}/"));
    assert_eq!(key_in(&slash).as_deref(), Ok(KEY));
    for wrong in [
        settings.replace("/v1", "/v1/other"),
        settings.replace("baseUrl", "missing"),
        settings.replace("experiential:", "another:"),
        settings.replace(KEY, "true"),
        settings.replace(KEY, "\"two words\""),
        format!("private error: [{KEY}"),
    ] {
        assert_eq!(key_in(&wrong), Err(Failure::Configuration));
    }
}

#[test]
fn a_key_reference_is_followed_and_a_bad_key_never_connects() {
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), format!("{KEY}\n")).unwrap();
    let reference = format!("RIYA_FILE:{}", file.path().display());
    assert_eq!(resolve(&reference).as_deref(), Ok(KEY));
    assert_eq!(resolve(KEY).as_deref(), Ok(KEY));
    for wrong in [
        "",
        " ",
        "key\r\nX-Injected: 1",
        "RIYA_FILE:relative",
        "RIYA_FILE:/missing/key",
        "RIYA_KEYCHAIN:",
    ] {
        assert_eq!(resolve(wrong), Err(Failure::Configuration), "{wrong:?}");
    }
}
