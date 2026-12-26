// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
mod support;

use psyche_types::Format;
use serde_json::{Value, json};
use std::{fs, path::Path, process::Output};
use support::Gateway;

const FORMATS: [Format; 2] = [Format::Messages, Format::Responses];
const LONG_KEY: &str = "sk-9f3kd02mfkq81";
const PROMPT: &str = "Read note.txt and report back.";

fn messages(block: Value, stop: &str) -> String {
    [
        json!({"type":"message_start","message":{}}),
        json!({"type":"content_block_start","index":0,"content_block":block}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":stop}}),
        json!({"type":"message_stop"}),
    ]
    .iter()
    .map(|event| format!("data: {event}\n\n"))
    .collect()
}

fn responses(item: Value) -> String {
    let event = json!({"type":"response.completed","response":{"output":[item]}});
    format!("data: {event}\n\n")
}

fn gateway(format: Format) -> Gateway {
    let args = json!({"path":"note.txt"});
    Gateway::new(match format {
        Format::Messages => vec![
            messages(
                json!({"type":"tool_use","id":"r1","name":"read","input":args}),
                "tool_use",
            ),
            messages(json!({"type":"text","text":"ALL DONE"}), "end_turn"),
        ],
        Format::Responses => vec![
            responses(json!({
                "type":"function_call","call_id":"r1","name":"read","arguments":args.to_string()
            })),
            responses(json!({
                "type":"message","role":"assistant",
                "content":[{"type":"output_text","text":"ALL DONE"}]
            })),
        ],
    })
}

fn run(root: &Path, server: &Gateway, format: Format, key: &str, session: &str) -> Output {
    support::binary()
        .current_dir(root.join("work"))
        .env("PSYCHE_HOME", root.join("home"))
        .env("PSYCHE_ENGINES", "none")
        .env("PSYCHE_FORMAT", format.name())
        .env("ICARUS_BASE_URL", server.base_url())
        .env("ICARUS_API_KEY", key)
        .args(["run", "--session", session, "--model", "fixture", PROMPT])
        .output()
        .unwrap()
}

fn read_result(format: Format, body: &Value) -> &str {
    match format {
        Format::Messages => {
            let result = body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|message| message["content"].as_array().unwrap())
                .find(|block| block["type"] == "tool_result" && block["tool_use_id"] == "r1")
                .expect("missing read result");
            assert_eq!(result["is_error"], false);
            result["content"].as_str().unwrap()
        }
        Format::Responses => {
            let result = body["input"]
                .as_array()
                .unwrap()
                .iter()
                .find(|item| item["type"] == "function_call_output" && item["call_id"] == "r1")
                .expect("missing read output");
            result["output"].as_str().unwrap()
        }
    }
}

fn read_then_answer(root: &Path, format: Format, key: &str, note: &str, expected: &str) {
    fs::create_dir(root.join("work")).unwrap();
    fs::write(root.join("work/note.txt"), note).unwrap();
    let server = gateway(format);
    let output = run(root, &server, format, key, "reading");
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    if key.len() >= 8 {
        assert!(!stdout.contains(key) && !stderr.contains(key));
    }
    assert_eq!(output.status.code(), Some(0), "{format:?}: {stderr}");
    assert!(stdout.contains("ALL DONE"));
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    for body in &requests {
        assert_eq!(body["model"], "fixture");
        if key.len() >= 8 {
            assert!(!body.to_string().contains(key));
        }
    }
    assert!(requests[0].to_string().contains(PROMPT));
    assert!(!requests[0].to_string().contains(expected));
    assert!(read_result(format, &requests[1]).contains(expected));
}

#[test]
fn ordinary_gateway_keys_allow_a_real_read_and_answer() {
    for key in ["local", "none", "x", LONG_KEY] {
        for format in FORMATS {
            let root = tempfile::tempdir().unwrap();
            let note = "orchard visitor 417";
            read_then_answer(root.path(), format, key, note, note);
        }
    }
}

fn check_home(dir: &Path, key: &str, expected: &str) -> usize {
    let mut results = 0;
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        assert!(!path.file_name().unwrap().to_string_lossy().contains(key));
        if path.is_dir() {
            results += check_home(&path, key, expected);
            continue;
        }
        let bytes = fs::read(&path).unwrap();
        assert!(!bytes.windows(key.len()).any(|w| w == key.as_bytes()));
        if path.extension().is_some_and(|ext| ext == "jsonl") {
            for line in std::str::from_utf8(&bytes).unwrap().lines() {
                let row: Value = serde_json::from_str(line).unwrap();
                for entry in row["lines"].as_array().unwrap() {
                    let line: Value = serde_json::from_str(entry.as_str().unwrap()).unwrap();
                    let item = &line["item"];
                    if item["kind"] == "tool_result" {
                        assert_eq!(item["data"]["how"], "done");
                        assert!(item["data"]["text"].as_str().unwrap().contains(expected));
                        results += 1;
                    }
                }
            }
        }
    }
    results
}

#[test]
fn eight_byte_gateway_key_is_masked_in_the_read_result_and_journal() {
    let key = "q7Bm4N2z";
    assert_eq!(key.len(), 8);
    let note = format!("orchard {key} visitor");
    let expected = "orchard «redacted-secret» visitor";
    for format in FORMATS {
        let root = tempfile::tempdir().unwrap();
        read_then_answer(root.path(), format, key, &note, expected);
        assert_eq!(check_home(&root.path().join("home"), key, expected), 1);
    }
}

#[test]
fn creation_and_fork_explain_the_new_identifier_limit() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join("work")).unwrap();
    let server = gateway(Format::Responses);
    let source = "s".repeat(111);
    let long = "t".repeat(112);
    fs::write(root.path().join("work/note.txt"), "read this").unwrap();
    assert!(
        run(root.path(), &server, Format::Responses, "local", &source)
            .status
            .success()
    );
    let create = run(root.path(), &server, Format::Responses, "local", &long);
    let fork = support::binary()
        .env("PSYCHE_HOME", root.path().join("home"))
        .args(["fork", &source, &long])
        .output()
        .unwrap();
    for result in [create, fork] {
        assert!(!result.status.success());
        let message = String::from_utf8(result.stderr).unwrap();
        assert!(message.contains("111 bytes"), "{message}");
    }
}

#[test]
fn hidden_session_name_is_refused_without_echoing_the_key() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join("work")).unwrap();
    let server = Gateway::new(vec![]);
    let session = format!("reading-{LONG_KEY}-today");
    let output = run(root.path(), &server, Format::Messages, LONG_KEY, &session);
    assert!(!output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(!stdout.contains(LONG_KEY) && !stderr.contains(LONG_KEY));
    let diagnostic = stderr.to_lowercase();
    assert!(diagnostic.contains("hidden") && diagnostic.contains("session"));
}
