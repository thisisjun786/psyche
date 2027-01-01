// SPDX-License-Identifier: AGPL-3.0-only
//! The model list that a screen receives comes from the connection in use.
#[allow(dead_code)]
mod support;

use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    process::Stdio,
    sync::mpsc,
    time::Duration,
};

/// Answers every request with this status and body, and reports its head.
fn serve(status: &'static str, body: String) -> (String, mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (tx, heads) = mpsc::channel();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut head = Vec::new();
            let mut byte = [0];
            while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap_or(0) == 1 {
                head.push(byte[0]);
            }
            let _ = tx.send(String::from_utf8(head).unwrap());
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    (base, heads)
}

fn models(base: &str) -> Value {
    let root = tempfile::tempdir().unwrap();
    let mut child = support::binary()
        .current_dir(root.path())
        .env("PSYCHE_HOME", root.path().join("home"))
        .env("PSYCHE_PRESET", "coding")
        .env_remove("PSYCHE_APPROVALS")
        .env("PSYCHE_ENGINES", "none")
        .env("PSYCHE_FORMAT", "openai-responses")
        .env("PSYCHE_CONTEXT_WINDOW", "20000")
        .env("ICARUS_BASE_URL", base)
        .env("ICARUS_API_KEY", "fixture-only")
        .args(["rpc", "--session", "list", "--model", "plum-2"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let output = BufReader::new(child.stdout.take().unwrap());
    let (tx, events) = mpsc::channel::<Value>();
    std::thread::spawn(move || {
        for line in output.lines().map_while(Result::ok) {
            if tx.send(serde_json::from_str(&line).unwrap()).is_err() {
                break;
            }
        }
    });
    writeln!(
        child.stdin.as_mut().unwrap(),
        "{}",
        json!({"type":"models","id":7})
    )
    .unwrap();
    let found = loop {
        let event = events.recv_timeout(Duration::from_secs(20)).unwrap();
        assert_ne!(event["type"], "error", "{event}");
        if event["type"] == "models" {
            break event;
        }
    };
    drop(child.stdin.take());
    child.wait().unwrap();
    found
}

#[test]
fn a_gateway_answers_with_its_own_models() {
    let body = json!({"object":"list","data":[{"id":"plum-3"},{"id":"plum-2"}]});
    let (base, heads) = serve("200 OK", body.to_string());
    let found = models(&base);
    assert_eq!(found["id"], 7);
    let route = &found["routes"][0];
    assert_eq!(
        (&route["active"], &route["source"]),
        (&json!(true), &json!("listed"))
    );
    let ids = route["models"].as_array().unwrap().iter().map(|m| &m["id"]);
    assert_eq!(ids.collect::<Vec<_>>(), ["plum-3", "plum-2"]);
    let head = heads.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(head.starts_with("GET /v1/models "), "{head}");
    assert!(!found.to_string().contains("fixture-only"));
}

#[test]
fn a_gateway_without_a_list_still_shows_the_configured_model_and_says_so() {
    let (base, _heads) = serve("404 Not Found", "{}".into());
    let found = models(&base);
    let route = &found["routes"][0];
    assert_eq!(
        (&route["active"], &route["source"]),
        (&json!(true), &json!("unlisted"))
    );
    let models = route["models"].as_array().unwrap();
    assert_eq!(models.len(), 1, "{found}");
    assert_eq!(models[0]["id"], "plum-2");
}
