//! The program on its example script: each step reaches a chat request in order, a stopped slow reply is used up, and
//! a request that is not a chat request takes no step. And with `--play`: each request is answered with its own step.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const CHAT: &str = "POST /v1/chat/completions";

/// Killed when the test ends, passed or not.
struct Mock(Child);

impl Drop for Mock {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn send(address: &str, request: &str) -> TcpStream {
    let mut socket = TcpStream::connect(address).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    write!(
        socket,
        "{request} HTTP/1.1\r\nHost: mock\r\nContent-Length: 2\r\n\r\n{{}}"
    )
    .unwrap();
    socket
}

fn answer(address: &str, request: &str) -> (u16, String) {
    let mut text = String::new();
    send(address, request).read_to_string(&mut text).unwrap();
    let (head, body) = text.split_once("\r\n\r\n").unwrap();
    let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    (status, body.to_owned())
}

fn events(body: &str) -> Vec<Value> {
    body.lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .filter(|data| *data != "[DONE]")
        .map(|data| serde_json::from_str(data).unwrap())
        .collect()
}

fn said(address: &str) -> String {
    let (status, body) = answer(address, CHAT);
    assert_eq!(status, 200, "{body}");
    events(&body)
        .iter()
        .filter_map(|event| event["choices"][0]["delta"]["content"].as_str())
        .collect()
}

fn called(address: &str) -> (String, Value) {
    let (status, body) = answer(address, CHAT);
    assert_eq!(status, 200, "{body}");
    let mut name = String::new();
    let mut arguments = String::new();
    for event in events(&body) {
        let call = &event["choices"][0]["delta"]["tool_calls"][0]["function"];
        name.push_str(call["name"].as_str().unwrap_or_default());
        arguments.push_str(call["arguments"].as_str().unwrap_or_default());
    }
    (name, serde_json::from_str(&arguments).unwrap())
}

fn mock(argument: &str) -> (Mock, String) {
    let mut mock = Mock(
        Command::new(env!("CARGO_BIN_EXE_psyche-mock-gateway"))
            .arg(argument)
            // A played mock runs until its input ends; the pipe stays open as long as the child is held.
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut line = String::new();
    BufReader::new(mock.0.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let address = line
        .trim()
        .strip_prefix("psyche-mock-gateway: listening on http://")
        .and_then(|base| base.strip_suffix("/v1"))
        .unwrap()
        .to_owned();
    (mock, address)
}

fn send_step(address: &str, path: &str, step: &Value) -> TcpStream {
    let step = step.to_string();
    let mut socket = TcpStream::connect(address).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    write!(
        socket,
        "POST {path} HTTP/1.1\r\nHost: mock\r\nContent-Length: {}\r\n\r\n{step}",
        step.len()
    )
    .unwrap();
    socket
}

fn played(address: &str, path: &str, step: &Value) -> (u16, String, String) {
    let mut text = String::new();
    send_step(address, path, step)
        .read_to_string(&mut text)
        .unwrap();
    let (head, body) = text.split_once("\r\n\r\n").unwrap();
    let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    (status, head.to_owned(), body.to_owned())
}

#[test]
fn with_play_each_request_is_answered_with_the_step_it_carries() {
    let (_mock, address) = mock("--play");
    let address = address.as_str();
    let chat = "/v1/chat/completions";

    let usage = json!({"prompt_tokens": 11, "completion_tokens": 3, "total_tokens": 14});
    let parts = json!({"parts": {"usage": usage, "parts": [
        {"text": "Looking."},
        {"call": {"name": "search", "arguments": {"query": "build"}}},
        {"text": "Wait."},
    ]}});
    let (status, _, body) = played(address, chat, &parts);
    assert_eq!(status, 200, "{body}");
    let events = events(&body);
    let deltas: Vec<&Value> = events
        .iter()
        .map(|event| &event["choices"][0]["delta"])
        .collect();
    assert_eq!(deltas[0]["content"], "Looking.");
    let call = &deltas[1]["tool_calls"][0];
    assert_eq!(call["function"]["name"], "search");
    assert_eq!(call["function"]["arguments"], r#"{"query":"build"}"#);
    assert_eq!(deltas[2]["content"], "Wait.");
    assert_eq!(events[3]["choices"][0]["finish_reason"], "tool_calls");
    assert_eq!(events[4]["usage"], usage);
    assert!(body.ends_with("data: [DONE]\n\n"), "{body}");

    let refuse = json!({"refuse": {"status": 429, "body": "{\"error\":{\"message\":\"slow down\"}}",
        "headers": {"retry-after": "120"}}});
    let (status, head, body) = played(address, chat, &refuse);
    assert_eq!(
        (status, body.as_str()),
        (429, r#"{"error":{"message":"slow down"}}"#)
    );
    assert!(head.contains("\r\nretry-after: 120"), "{head}");

    let (status, _, body) = played(address, chat, &json!("cut"));
    assert_eq!(status, 200);
    assert!(
        body.contains("\"content\":\"x\"") && !body.contains("[DONE]"),
        "{body}"
    );
    let (_, _, body) = played(address, "/v1/messages", &json!("cut"));
    assert!(
        body.starts_with("event: message_start\ndata: ") && !body.contains("message_stop"),
        "{body}"
    );
    let (_, _, body) = played(address, "/v1/responses", &json!("cut"));
    assert!(
        body.contains("response.created") && !body.contains("response.completed"),
        "{body}"
    );

    let mut held = BufReader::new(send_step(address, chat, &json!({"hold": ["Thinking"]})));
    let mut line = String::new();
    while !line.contains("Thinking") {
        line.clear();
        assert_ne!(held.read_line(&mut line).unwrap(), 0, "the reply ended");
    }

    let (status, _, body) = played(address, chat, &json!({"sing": []}));
    assert_eq!(status, 400);
    assert!(body.contains("is not a step"), "{body}");
}

/// The endpoints of Psyche's two direct formats answer in their own events, not in chat completion chunks.
#[test]
fn a_step_is_answered_in_the_format_of_the_endpoint() {
    let (_mock, address) = mock("--play");
    let usage = json!({"prompt_tokens": 12, "prompt_cache_hit_tokens": 3, "completion_tokens": 4});
    let step = json!({"parts": {"model": "m-1", "usage": usage, "parts": [
        {"text": "Look"},
        {"text": "ing."},
        {"call": {"name": "read", "arguments": {"path": "a"}}},
    ]}});
    let play = |path: &str| {
        let (status, _, body) = played(&address, path, &step);
        assert_eq!(status, 200, "{body}");
        assert!(
            !body.contains("[DONE]") && !body.contains("choices"),
            "{body}"
        );
        let named = body.lines().filter_map(|line| line.strip_prefix("event: "));
        let events = events(&body);
        assert!(
            named.eq(events.iter().map(|e| e["type"].as_str().unwrap())),
            "{body}"
        );
        events
    };
    let fragments = |events: &[Value], kind: &str, at: &str| -> String {
        let of = events.iter().filter(|e| e["type"] == kind);
        of.filter_map(|e| e.pointer(at)?.as_str()).collect()
    };

    let events = play("/v1/responses");
    assert_eq!(events[0]["type"], "response.created");
    assert_eq!(
        fragments(&events, "response.output_text.delta", "/delta"),
        "Looking."
    );
    let last = &events[events.len() - 1];
    assert_eq!(last["type"], "response.completed");
    let done = &last["response"];
    assert_eq!(
        (&done["status"], &done["model"]),
        (&json!("completed"), &json!("m-1"))
    );
    assert_eq!(done["output"][0]["content"][0]["text"], "Looking.");
    let call = &done["output"][1];
    assert_eq!(
        (&call["type"], &call["name"]),
        (&json!("function_call"), &json!("read"))
    );
    assert_eq!(call["arguments"], r#"{"path":"a"}"#);
    assert_eq!(
        done["usage"],
        json!({"input_tokens": 12, "input_tokens_details": {"cached_tokens": 3}, "output_tokens": 4})
    );

    let events = play("/v1/messages");
    assert_eq!(events[0]["type"], "message_start");
    assert_eq!(events[0]["message"]["model"], "m-1");
    let delta = "content_block_delta";
    assert_eq!(fragments(&events, delta, "/delta/text"), "Looking.");
    assert_eq!(
        fragments(&events, delta, "/delta/partial_json"),
        r#"{"path":"a"}"#
    );
    let blocks = events.iter().filter(|e| e["type"] == "content_block_start");
    let blocks: Vec<_> = blocks
        .map(|e| (&e["index"], &e["content_block"]["type"]))
        .collect();
    assert_eq!(
        blocks,
        [(&json!(0), &json!("text")), (&json!(1), &json!("tool_use"))]
    );
    let [.., end, stop] = &events[..] else {
        panic!("{events:?}")
    };
    assert_eq!(end["delta"]["stop_reason"], "tool_use");
    assert_eq!(
        end["usage"],
        json!({"input_tokens": 9, "cache_read_input_tokens": 3, "output_tokens": 4})
    );
    assert_eq!(stop["type"], "message_stop");
}

#[test]
fn the_example_script_plays_its_steps_in_order() {
    let (_mock, address) = mock(concat!(env!("CARGO_MANIFEST_DIR"), "/script.example.json"));
    let address = address.as_str();

    assert_eq!(said(address), "Hello. This is the mock model.");
    assert_eq!(answer(address, "GET /v1/models").0, 404);
    assert_eq!(
        said(address),
        "This answer comes in three bubbles.\n[next]\nThis is the second.\n[next]\nAnd the third."
    );
    assert_eq!(
        called(address),
        (
            "terminal".into(),
            json!({"command": "echo hello from the mock"})
        )
    );
    assert_eq!(said(address), "The command printed its line.");
    assert_eq!(
        called(address),
        (
            "clarify".into(),
            json!({"question": "Which colour?", "choices": ["Red", "Green", "Blue"]})
        )
    );
    assert_eq!(said(address), "Noted.");
    assert_eq!(
        called(address),
        (
            "terminal".into(),
            json!({"command": "mkdir -p mock-demo && rm -r mock-demo"})
        )
    );
    assert_eq!(said(address), "The approval step is done.");

    let mut slow = BufReader::new(send(address, CHAT));
    let mut arrived = Vec::new();
    while arrived.len() < 2 {
        let mut line = String::new();
        slow.read_line(&mut line).unwrap();
        if line.contains("\"content\"") {
            arrived.push(Instant::now());
        }
    }
    assert!(arrived[1] - arrived[0] >= Duration::from_millis(400));
    drop(slow);

    let (status, body) = answer(address, CHAT);
    assert_eq!(status, 400);
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["error"]["message"],
        "the script says this step fails"
    );
}

#[test]
fn a_played_mock_exits_when_its_input_ends() {
    let (mut mock, _) = mock("--play");
    drop(mock.0.stdin.take());
    let deadline = Instant::now() + Duration::from_secs(20);
    while mock.0.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "the mock outlived its input");
        std::thread::sleep(Duration::from_millis(20));
    }
}
