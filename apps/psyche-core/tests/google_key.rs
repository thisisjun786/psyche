// SPDX-License-Identifier: AGPL-3.0-only
//! A conversation on a Google API key, through the Chat Completions endpoint
//! that Google serves for such keys. A local server stands in for Google.
#[allow(dead_code)]
mod support;

use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::Path,
    process::Output,
    sync::{Arc, Mutex},
    time::Duration,
};

const KEY: &str = "fixture-google-key";
const MODEL: &str = "gemini-4-neon";
const SIGNATURE: &str = "c2lnbmF0dXJlK2E/Yg==";

struct Seen {
    line: String,
    headers: String,
    body: Value,
}

struct Google {
    url: String,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl Google {
    fn new(replies: Vec<String>) -> Self {
        let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let url = format!("http://{}/v1beta/openai/", server.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let requests = seen.clone();
        std::thread::spawn(move || {
            for reply in replies {
                let (mut stream, _) = server.accept().unwrap();
                let wait = Some(Duration::from_secs(10));
                stream.set_read_timeout(wait).unwrap();
                let mut input = BufReader::new(&mut stream);
                let mut line = String::new();
                input.read_line(&mut line).unwrap();
                let (mut headers, mut length) = (String::new(), 0);
                loop {
                    let mut header = String::new();
                    input.read_line(&mut header).unwrap();
                    if header.trim().is_empty() {
                        break;
                    }
                    let header = header.to_lowercase();
                    if let Some(value) = header.strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap();
                    }
                    headers += &header;
                }
                let mut body = vec![0; length];
                input.read_exact(&mut body).unwrap();
                let body = serde_json::from_slice(&body).unwrap();
                requests.lock().unwrap().push(Seen {
                    line,
                    headers,
                    body,
                });
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{reply}", reply.len()).unwrap();
            }
        });
        Self { url, seen }
    }
}

fn stream(delta: Value, finish: &str) -> String {
    let part = json!({"model":MODEL,"choices":[{"index":0,"delta":delta,"finish_reason":finish}]});
    let usage = json!({"model":MODEL,"choices":[],"usage":{"prompt_tokens":20,"completion_tokens":3,"total_tokens":23}});
    format!("data: {part}\n\ndata: {usage}\n\ndata: [DONE]\n\n")
}

fn run(root: &Path, server: &Google, words: &str) -> Output {
    let key = root.join("google-key");
    fs::write(&key, format!("{KEY}\n")).unwrap();
    support::binary()
        .current_dir(root.join("work"))
        .env("PSYCHE_PRESET", "coding")
        .env_remove("PSYCHE_APPROVALS")
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("PSYCHE_HOME", root.join("home"))
        .env("PSYCHE_ENGINES", "none")
        .env("PSYCHE_FORMAT", "openai-responses")
        .env("PSYCHE_GATEWAY", "RIYA")
        .env("RIYA_ACCOUNT", "google")
        .env("ICARUS_BASE_URL", &server.url)
        .env("ICARUS_API_KEY", format!("RIYA_FILE:{}", key.display()))
        .args(["run", "--session", "work", "--model", MODEL])
        .args(["--effort", "high", "--jsonl", words])
        .output()
        .unwrap()
}

#[test]
fn a_google_key_answers_uses_tools_and_continues_after_a_restart() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    fs::create_dir(root.join("work")).unwrap();
    fs::write(root.join("work/one"), "tide\n").unwrap();
    fs::write(root.join("work/two"), "ebb\n").unwrap();
    let call = |index: usize, id: &str, path: &str| {
        json!({"index":index,"id":id,"type":"function",
            "function":{"name":"read","arguments":json!({"path":path}).to_string()}})
    };
    // Google signs only the first of several calls in one answer.
    let mut signed = call(0, "a", "one");
    let extra = json!({"google":{"thought_signature":SIGNATURE}});
    signed["extra_content"] = extra.clone();
    let server = Google::new(vec![
        stream(
            json!({"role":"assistant","tool_calls":[signed, call(1, "b", "two")]}),
            "tool_calls",
        ),
        stream(json!({"content":"Tide and ebb."}), "stop"),
        stream(json!({"content":"You are welcome."}), "stop"),
    ]);
    for (words, answer) in [
        ("Read both files.", "Tide and ebb."),
        ("Thanks.", "You are welcome."),
    ] {
        let output = run(root, &server, words);
        let events = String::from_utf8(output.stdout).unwrap();
        assert!(output.status.success(), "{events}");
        assert!(events.contains(answer), "{events}");
        assert!(!events.contains(KEY));
    }

    let seen = server.seen.lock().unwrap();
    assert_eq!(seen.len(), 3);
    for request in seen.iter() {
        assert!(
            request
                .line
                .starts_with("POST /v1beta/openai/chat/completions "),
            "{}",
            request.line
        );
        let bearer = format!("authorization: bearer {KEY}\r\n");
        assert!(request.headers.contains(&bearer));
        assert_eq!(request.body["model"], MODEL);
        assert_eq!(request.body["reasoning_effort"], "high");
        assert!(!request.body.to_string().contains(KEY));
    }
    // The signature returns on its own call, also from the journal.
    for request in &seen[1..] {
        let messages = request.body["messages"].as_array().unwrap();
        let at = messages.iter().position(|m| m["tool_calls"].is_array());
        let at = at.unwrap();
        let calls = messages[at]["tool_calls"].as_array().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0]["extra_content"], extra);
        assert!(calls[1].get("extra_content").is_none());
        for (n, (id, text)) in [("a", "tide"), ("b", "ebb")].into_iter().enumerate() {
            let result = &messages[at + 1 + n];
            assert_eq!(result["tool_call_id"], id);
            assert!(result["content"].as_str().unwrap().contains(text));
        }
    }
}
