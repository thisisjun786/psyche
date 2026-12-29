// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! `PSYCHE_CALL_KINDS` end to end, with a separate local provider for each side.
// Only the command builder is needed here.
#[allow(dead_code)]
mod support;

use psyche_cognition::mind::engine::kind;
use psyche_outlets::commit::RecordReader;
use psyche_runtime::drive::{receipts::FileReceipts, seat::FileSeat};
use psyche_types::{Entry, Format, Owner, SessionKey};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::Path,
    process::{Command, Output},
    sync::{Arc, Mutex},
    time::Duration,
};

const FACT: &str = "The orchard is in Bristol.";
const KEY: &str = "separate-provider-credential";

struct Call {
    head: String,
    body: Value,
}

/// Answer every request until the test ends.
struct Provider {
    url: String,
    seen: Arc<Mutex<Vec<Call>>>,
}

impl Provider {
    fn new(reply: impl Fn(&Value) -> String + Send + 'static) -> Self {
        let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let url = format!("http://{}/v1", server.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let calls = seen.clone();
        std::thread::spawn(move || {
            while let Ok((mut stream, _)) = server.accept() {
                let limit = Some(Duration::from_secs(10));
                stream.set_read_timeout(limit).unwrap();
                let mut input = BufReader::new(&mut stream);
                let mut head = String::new();
                while !head.ends_with("\r\n\r\n") {
                    assert_ne!(input.read_line(&mut head).unwrap(), 0);
                }
                let head = head.to_ascii_lowercase();
                let length = head
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length: "))
                    .unwrap()
                    .parse()
                    .unwrap();
                let mut bytes = vec![0; length];
                input.read_exact(&mut bytes).unwrap();
                let body = serde_json::from_slice(&bytes).unwrap();
                let text = reply(&body);
                calls.lock().unwrap().push(Call { head, body });
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{text}",
                    text.len()
                );
            }
        });
        Self { url, seen }
    }

    fn take(&self) -> Vec<Call> {
        std::mem::take(&mut *self.seen.lock().unwrap())
    }

    fn endpoint(&self, format: &str) -> Value {
        json!({"url":self.url, "wire_format":format, "api_key_env":"PSYCHE_KEY_SEPARATE"})
    }
}

fn responses(text: &str) -> String {
    let event = json!({"type":"response.completed","response":{"output":[
        {"type":"reasoning","encrypted_content":"bound-to-first-provider"},
        {"type":"message","role":"assistant","content":[{"type":"output_text","text":text}]}
    ]}});
    format!("data: {event}\n\n")
}

fn chat(model: &Value, text: &str) -> String {
    let event = json!({"model":model,"choices":[{"index":0,"delta":{"content":text},
        "finish_reason":"stop"}],"usage":{"prompt_tokens":8,"prompt_tokens_details":
        {"cached_tokens":5},"completion_tokens":2}});
    format!("data: {event}\n\ndata: [DONE]\n\n")
}

fn messages(text: &str) -> String {
    [
        json!({"type":"message_start","message":{"usage":{"input_tokens":7}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":text}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":3}}),
        json!({"type":"message_stop"}),
    ]
    .iter()
    .map(|e| format!("data: {e}\n\n"))
    .collect()
}

/// Keep the first line the person said and nothing else.
fn claims(input: &str) -> String {
    let input: Value = serde_json::from_str(input).unwrap();
    let line = &input["new"][0];
    let claims = if line["text"].as_str().unwrap().contains("orchard") {
        json!([{"line":line["line"],"text":FACT,"holder":line["speaker"],"kind":"fact"}])
    } else {
        json!([])
    };
    json!({"claims":claims}).to_string()
}

fn run(root: &Path, first: &Provider, table: &Value, setup: impl Fn(&mut Command)) -> Output {
    let work = root.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let mut command = support::binary();
    command
        .current_dir(work)
        .env("PSYCHE_HOME", root)
        .env("PSYCHE_FORMAT", "openai-responses")
        .env("ICARUS_BASE_URL", &first.url)
        .env("ICARUS_API_KEY", "local")
        .env("PSYCHE_CALL_KINDS", table.to_string())
        .env("PSYCHE_KEY_SEPARATE", KEY)
        .args(["run", "--model", "fixture"]);
    setup(&mut command);
    command.output().unwrap()
}

fn succeeded(output: &Output) {
    assert!(output.status.success(), "{output:?}");
}

fn owner() -> Owner {
    Owner::new("psyche", "local", "core").unwrap()
}

/// Extract from one ended conversation on the second provider.
async fn extracted(format: &str, thinking: Value) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let first = Provider::new(|_| responses("DONE"));
    let second = Provider::new(|body| {
        if let Some(text) = body["messages"][1]["content"].as_str() {
            return chat(&body["model"], &claims(text));
        }
        messages(&claims(
            body["messages"][0]["content"][0]["text"].as_str().unwrap(),
        ))
    });
    let table = json!({"extract":{"model":"tiny", "thinking":thinking,
        "max_output_tokens":5000, "endpoint":second.endpoint(format)}});
    succeeded(&run(root, &first, &table, |c| {
        c.args(["--session", "seed", "--engines", "none"])
            .arg("My orchard is in Bristol.");
    }));
    assert!(second.take().is_empty());
    succeeded(&run(root, &first, &table, |c| {
        c.args(["--session", "next", "--engines", "moirai"])
            .args(["--wait-engines", "Hello"]);
    }));

    for call in first.take() {
        assert_ne!(call.body["model"], "tiny");
        assert!(!call.head.contains(KEY) && !call.body.to_string().contains(KEY));
        // Extraction never falls back to the conversation's provider.
        assert_ne!(call.body["text"]["format"]["name"], "form_draw");
    }
    let calls = second.take();
    assert!(!calls.is_empty());
    for call in &calls {
        assert_eq!(call.body["model"], "tiny");
        assert_eq!(call.body["max_tokens"], 5000);
        assert!(call.head.contains(KEY) && !call.head.contains("local\r\n"));
    }

    let sessions = root.join("sessions");
    let seat = FileSeat::open(sessions.join("engines.json")).unwrap();
    let rows = seat.read("moirai", &owner(), 0, usize::MAX).await.unwrap();
    let kept: Vec<_> = rows
        .iter()
        .filter(|row| row.proposal.kind == kind::CLAIM)
        .collect();
    assert_eq!(kept.len(), 1);
    assert!(kept[0].proposal.body.0.contains(FACT));
    let attempts = FileReceipts::at(&sessions).read(&owner()).unwrap().attempts;
    let draws: Vec<_> = attempts
        .iter()
        .filter(|a| a.receipt.model == "tiny")
        .collect();
    assert_eq!(draws.len(), calls.len());
    for draw in draws {
        assert!(draw.receipt.output.is_some());
        let expected = if format == "openai-chat" {
            Format::Responses
        } else {
            Format::Messages
        };
        assert_eq!(draw.receipt.format, expected);
    }
    for file in std::fs::read_dir(&sessions).unwrap() {
        let path = file.unwrap().path();
        if path.is_file() {
            let bytes = std::fs::read(&path).unwrap();
            assert!(!String::from_utf8_lossy(&bytes).contains(KEY), "{path:?}");
        }
    }
    calls.into_iter().next().unwrap().body
}

#[tokio::test]
async fn extraction_uses_its_own_provider_with_thinking_off() {
    let body = extracted("openai-chat", json!("off")).await;
    assert_eq!(body["thinking"], json!({"type":"disabled"}));
    assert!(body.get("reasoning_effort").is_none());
}

#[tokio::test]
async fn an_overridden_effort_still_matches_the_extraction_reply() {
    let body = extracted("openai-chat", json!("low")).await;
    assert_eq!(body["reasoning_effort"], "low");
    assert!(body.get("thinking").is_none());
    let body = extracted("anthropic-messages", json!("low")).await;
    assert_eq!(body["output_config"]["effort"], "low");
}

#[tokio::test]
async fn a_thinking_budget_reaches_both_protocols_that_accept_one() {
    let budget = json!({"budget_tokens":2000});
    let body = extracted("openai-chat", budget.clone()).await;
    assert_eq!(body["reasoning"], json!({"max_tokens":2000}));
    let body = extracted("anthropic-messages", budget).await;
    assert_eq!(
        body["thinking"],
        json!({"type":"enabled","budget_tokens":2000})
    );
}

#[test]
fn a_separate_summary_provider_never_receives_items_bound_to_the_chat() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let first = Provider::new(|_| responses("DONE"));
    let second = Provider::new(|_| messages("private handoff"));
    // The same model name on both sides must not make the items portable.
    let table = json!({"summary":{"model":"fixture", "thinking":"off", "max_output_tokens":700,
        "endpoint":second.endpoint("anthropic-messages")}});
    let old = "old inventory ".repeat(800);
    for prompt in [old.as_str(), "current question"] {
        succeeded(&run(root, &first, &table, |c| {
            c.env("PSYCHE_CONTEXT_WINDOW", "18384").args([
                "--session",
                "long",
                "--engines",
                "none",
                prompt,
            ]);
        }));
    }
    let [summary] = second.take().try_into().ok().unwrap();
    assert_eq!(summary.body["max_tokens"], 700);
    assert_eq!(summary.body["thinking"]["type"], "disabled");
    let text = summary.body.to_string();
    assert!(text.contains("old inventory") && text.contains("DONE"));
    assert!(!text.contains("bound-to-first-provider"));
    let chats = first.take();
    assert_eq!(chats.len(), 2);
    assert!(chats[1].body.to_string().contains("private handoff"));

    let key = SessionKey {
        owner: owner(),
        name: "long".into(),
    };
    let entries = psyche_record::Sessions::at(root.join("sessions"))
        .entries(&key)
        .unwrap();
    let formats: Vec<_> = entries
        .items
        .iter()
        .filter_map(|item| match &item.event {
            Entry::Used(receipt) => Some((receipt.format, receipt.plain)),
            _ => None,
        })
        .collect();
    assert_eq!(
        formats,
        [
            (Format::Responses, None),
            (Format::Messages, Some(7)),
            (Format::Responses, None)
        ]
    );
}

#[test]
fn the_conversation_can_leave_the_shared_provider() {
    let dir = tempfile::tempdir().unwrap();
    let first = Provider::new(|_| responses("unused"));
    let second = Provider::new(|_| messages("DONE"));
    let table = json!({"chat":{"thinking":{"budget_tokens":1024}, "max_output_tokens":3000,
        "endpoint":second.endpoint("anthropic-messages")}});
    let output = run(dir.path(), &first, &table, |c| {
        c.args(["--session", "direct", "--engines", "none", "Hello"]);
    });
    succeeded(&output);
    assert!(first.take().is_empty());
    let [call] = second.take().try_into().ok().unwrap();
    assert_eq!(call.body["max_tokens"], 3000);
    assert_eq!(call.body["thinking"]["budget_tokens"], 1024);
}

#[test]
fn the_chat_output_limit_follows_its_option_table_variable_and_window() {
    let dir = tempfile::tempdir().unwrap();
    let first = Provider::new(|_| responses("DONE"));
    let limit = |session: &str, table: Value, setup: &dyn Fn(&mut Command)| {
        succeeded(&run(dir.path(), &first, &table, |c| {
            setup(c);
            c.args(["--session", session, "--engines", "none", "Hello"]);
        }));
        let [call] = first.take().try_into().ok().unwrap();
        call.body["max_output_tokens"].clone()
    };
    let table = || json!({"chat":{"max_output_tokens":3000}});
    assert_eq!(limit("default", json!({}), &|_| ()), 32_768);
    assert_eq!(limit("table", table(), &|_| ()), 3000);
    let variable = |c: &mut Command| {
        c.env("PSYCHE_MAX_OUTPUT", "64000");
    };
    assert_eq!(limit("variable", json!({}), &variable), 64_000);
    assert_eq!(limit("both", table(), &variable), 3000);
    let option = |c: &mut Command| {
        variable(c);
        c.args(["--max-output", "50000"]);
    };
    assert_eq!(limit("option", table(), &option), 50_000);
    // The recorded limit stays with the session.
    assert_eq!(limit("option", json!({}), &|_| ()), 50_000);
    let output = run(dir.path(), &first, &json!({}), |c| {
        c.args(["--session", "option", "--max-output", "9", "Hello"]);
    });
    assert_eq!(output.status.code(), Some(4), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("output limit differs"));

    // A configured window lowers one request, never the recorded limit.
    let window = |c: &mut Command| {
        c.env("PSYCHE_CONTEXT_WINDOW", "32768");
    };
    assert_eq!(limit("window", json!({}), &window), 16_384);
    assert_eq!(limit("window", json!({}), &|_| ()), 32_768);
    let output = run(dir.path(), &first, &json!({}), |c| {
        c.env("PSYCHE_MAX_OUTPUT", "none").args(["Hello"]);
    });
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    assert!(first.take().is_empty());
}

#[test]
fn an_invalid_table_stops_the_start_before_a_session_or_request_exists() {
    let dir = tempfile::tempdir().unwrap();
    let first = Provider::new(|_| responses("unused"));
    for (table, reason) in [
        (json!({"unknown":{}}), "unknown call kind"),
        (
            json!({"extract":{"thinking":"extreme"}}),
            "extract.thinking must be",
        ),
        (
            json!({"extract":{"thinking":{"budget_tokens":2000}}}),
            "openai-responses accepts only effort levels",
        ),
    ] {
        let output = run(dir.path(), &first, &table, |c| {
            c.args(["--session", "never", "--engines", "none", "Hello"]);
        });
        assert_eq!(output.status.code(), Some(3), "{output:?}");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains(reason), "{error}");
        assert!(!error.contains(KEY));
    }
    assert!(first.take().is_empty());
    let key = SessionKey {
        owner: owner(),
        name: "never".into(),
    };
    let sessions = psyche_record::Sessions::at(dir.path().join("sessions"));
    assert!(sessions.entries(&key).is_err());
}

#[test]
fn a_failed_or_paused_route_never_moves_to_another_provider() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let first = Provider::new(|_| responses("DONE"));
    let second = Provider::new(|_| {
        let error = json!({"type":"error","error":{"type":"authentication_error",
            "message":"invalid credential"}});
        format!("data: {error}\n\n")
    });
    let table = json!({"extract":{"model":"tiny",
        "endpoint":second.endpoint("anthropic-messages")}});
    let turn = |session: &str, engines: &str, calls: &str| {
        run(root, &first, &table, |c| {
            c.env("PSYCHE_BACKGROUND_CALLS", calls)
                .args(["--session", session, "--engines", engines])
                .args(["--wait-engines", "My orchard is in Bristol."]);
        })
    };
    succeeded(&turn("seed", "none", "64"));
    first.take();
    // The shared background limit covers a separate connection too.
    for (session, calls) in [("paused", "0"), ("failed", "64")] {
        turn(session, "moirai", calls);
        assert_eq!(second.take().is_empty(), calls == "0");
        let chats = first.take();
        assert!(!chats.is_empty());
        for call in chats {
            assert_eq!(call.body["model"], "fixture");
            assert!(call.body["text"]["format"].is_null());
        }
    }
}

/// Extraction calls of a reopened session that already spent its allowance.
fn after_spending(calls: u64, tokens: u64, days_ago: u64) -> usize {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let first = Provider::new(|_| responses("DONE"));
    let second = Provider::new(|body| {
        let input = body["messages"][1]["content"].as_str().unwrap();
        chat(&body["model"], &claims(input))
    });
    let table = json!({"extract":{"model":"tiny","endpoint":second.endpoint("openai-chat")}});
    let turn = |engines: &str, text: &str| {
        succeeded(&run(root, &first, &table, |c| {
            c.args(["--session", "long", "--engines", engines])
                .args(["--wait-engines", text]);
        }));
    };
    turn("none", "My orchard is in Bristol.");
    let ledger = std::fs::read_dir(root.join("sessions"))
        .unwrap()
        .map(|file| file.unwrap().path())
        .find(|path| path.extension().is_some_and(|e| e == "ledger"))
        .unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let mut file = std::fs::File::options().append(true).open(ledger).unwrap();
    for _ in 0..calls {
        let started = json!({"Started":{"task":"Memory","at":now - days_ago * 86_400}});
        let charge = json!({"tokens":tokens / calls,"cost_micros":null,"incomplete":false});
        let receipt = json!({"Receipt":{"task":"Memory","charge":charge,"completion":"Completed"}});
        write!(file, "{started}\n{receipt}\n").unwrap();
    }
    turn("moirai", "Hello");
    second.take().len()
}

#[test]
fn a_long_conversation_keeps_learning_and_the_daily_limit_renews() {
    // The limits that once ended memory work for the whole conversation.
    assert!(after_spending(64, 128_000, 0) > 0);
    assert_eq!(after_spending(512, 512, 0), 0);
    assert!(after_spending(512, 2_048_000, 1) > 0);
}
