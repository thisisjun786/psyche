// SPDX-License-Identifier: AGPL-3.0-only
//! Pieria's opt-in features in the real program, against a scripted gateway.
mod support;

#[path = "pieria/adaptation.rs"]
mod adaptation;
#[path = "pieria/contacts.rs"]
mod contacts;
#[path = "pieria/direct.rs"]
mod direct;
#[path = "pieria/extras.rs"]
mod extras;
#[path = "pieria/moved.rs"]
mod moved;
#[path = "pieria/promised_work.rs"]
mod promised_work;
#[path = "pieria/relayed.rs"]
mod relayed;

use psys_mock_gateway::{MockGateway, Reply};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, channel},
    },
    time::{Duration, Instant},
};
use support::Gateway;

fn message(item: &Value) -> String {
    let usage = json!({"input_tokens":30,"output_tokens":4,
        "input_tokens_details":{"cached_tokens":10}});
    let response = json!({"output":[item],"usage":usage});
    let event = json!({"type":"response.completed","response":response});
    format!("data: {event}\n\n")
}

fn answer() -> String {
    message(&json!({
        "type":"message","role":"assistant","content":[{"type":"output_text","text":"DONE"}]
    }))
}

fn writer() -> Gateway {
    Gateway::new(vec![answer(); 40])
}

fn command(root: &Path, writer: &Gateway) -> Command {
    command_to(root, &writer.base_url())
}

fn command_to(root: &Path, writer: &str) -> Command {
    let work = root.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let mut command = support::binary();
    command
        .current_dir(work)
        .env("PSYCHE_HOME", root)
        .env("PSYCHE_FORMAT", "openai-responses")
        .env("PSYCHE_ENGINES", "pieria")
        .env("ICARUS_BASE_URL", writer)
        .env("ICARUS_API_KEY", "local");
    command
}

/// Whether a judge is asked what a message meant or whether an answer claims too
/// much. That follows every turn, so tests of other judgments leave it out.
fn reading(body: &Value) -> bool {
    body.to_string()
        .contains("What does this sentence ask about the agent's own")
        || reviewing(body)
}

/// Whether a judge is asked about an answer that is out, or beside it how much
/// thought the message needs. No message waits for either.
fn reviewing(body: &Value) -> bool {
    let body = body.to_string();
    body.contains("An AI agent ended its turn")
        || body.contains("How much reasoning does an AI agent need")
}

/// The reply to such a request in which the message meant nothing for later,
/// except that `judge` can say otherwise of the question with this text.
fn read_as(body: &Value, judge: impl Fn(&str) -> Option<Value>) -> Reply {
    let asked = body["input"][0]["content"].to_string();
    let questions = body["text"]["format"]["schema"]["properties"].as_object();
    let answers: serde_json::Map<_, _> = questions
        .unwrap()
        .iter()
        .map(|(name, shape)| {
            let own = asked.split(&format!("{name}:")).nth(1).unwrap_or(&asked);
            let next = name[1..].parse::<usize>().unwrap() + 1;
            let own = own.split(&format!("q{next}:")).next().unwrap();
            let plain = match shape["properties"].get("yes") {
                Some(_) => json!({"yes":0.05}),
                None => {
                    json!({"choice":shape["properties"]["choice"]["enum"][2],"confidence":0.95})
                }
            };
            (name.clone(), judge(own).unwrap_or(plain))
        })
        .collect();
    Reply::Raw(message(&json!({
        "type":"message","role":"assistant",
        "content":[{"type":"output_text","text":Value::Object(answers).to_string()}]
    })))
}

/// Answer the conversation as usual and each private judgment with `judge`,
/// which reads the question text and fills in every requested field.
fn judging(judge: impl Fn(&str, &str) -> Value + Send + Sync + 'static) -> MockGateway {
    judging_while(Arc::new(AtomicBool::new(true)), judge)
}

/// The same, but busy for every private judgment unless `alive`.
fn judging_while(
    alive: Arc<AtomicBool>,
    judge: impl Fn(&str, &str) -> Value + Send + Sync + 'static,
) -> MockGateway {
    MockGateway::answering(move |request| {
        let format = &request.body["text"]["format"];
        if format["type"] != "json_schema" {
            return Reply::Raw(answer());
        }
        if !alive.load(Ordering::Relaxed) {
            return Reply::Busy(0);
        }
        if reading(&request.body) {
            let lasts = json!({"choice":"standing instruction","confidence":0.95});
            return read_as(&request.body, |question| {
                question.contains("From now on,").then(|| lasts.clone())
            });
        }
        let input = request.body["input"].to_string();
        let questions = format["schema"]["properties"].as_object().unwrap();
        let answers: serde_json::Map<_, _> = questions
            .iter()
            .map(|(name, shape)| {
                let kind = if shape["properties"].get("yes").is_some() {
                    "yes"
                } else if shape["properties"]["choice"]["type"] == "integer" {
                    "grade"
                } else {
                    "action"
                };
                (name.clone(), judge(kind, &input))
            })
            .collect();
        Reply::Raw(message(&json!({
            "type":"message","role":"assistant",
            "content":[{"type":"output_text","text":Value::Object(answers).to_string()}]
        })))
    })
}

fn private(gateway: &MockGateway) -> Vec<Value> {
    let requests = gateway.requests().into_iter().map(|r| r.body.clone());
    requests
        .filter(|body| body["text"]["format"]["type"] == "json_schema" && !reading(body))
        .collect()
}

/// One open conversation over the pipe.
struct Rpc {
    child: Child,
    input: Option<ChildStdin>,
    events: Receiver<Value>,
    /// Events that arrived while waiting for something else.
    early: Vec<Value>,
    id: u64,
}

impl Rpc {
    fn open(mut command: Command, session: &str) -> Self {
        let mut child = command
            .args(["rpc", "--model", "fixture", "--session", session])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input = child.stdin.take();
        let output = BufReader::new(child.stdout.take().unwrap());
        let (tx, events) = channel();
        std::thread::spawn(move || {
            for line in output.lines() {
                let _ = tx.send(serde_json::from_str(&line.unwrap()).unwrap());
            }
        });
        let mut rpc = Self {
            child,
            input,
            events,
            early: vec![],
            id: 0,
        };
        rpc.wait("ready");
        rpc
    }

    fn until(&mut self, wanted: impl Fn(&Value) -> bool, limit: Duration) -> Option<Value> {
        if let Some(at) = self.early.iter().position(&wanted) {
            return Some(self.early.remove(at));
        }
        let end = Instant::now() + limit;
        while let Ok(event) = self
            .events
            .recv_timeout(end.saturating_duration_since(Instant::now()))
        {
            if wanted(&event) {
                return Some(event);
            }
            self.early.push(event);
        }
        None
    }

    fn wait(&mut self, kind: &str) -> Value {
        let found = self.until(|e| e["type"] == kind, Duration::from_secs(20));
        found.unwrap_or_else(|| panic!("no {kind} in {:?}", self.early))
    }

    /// Whether nothing of this kind arrives while the ticker keeps running.
    fn silent(&mut self, kind: &str) -> bool {
        self.until(|e| e["type"] == kind, Duration::from_millis(1500))
            .is_none()
    }

    fn ask(&mut self, mut request: Value) -> Value {
        self.id += 1;
        let id = self.id;
        request["id"] = id.into();
        writeln!(self.input.as_mut().unwrap(), "{request}").unwrap();
        self.until(|e| e["id"] == id, Duration::from_secs(20))
            .expect("a reply")
    }

    /// Say something, wait for the answer and return the line's number.
    fn say(&mut self, text: &str) -> u64 {
        let accepted = self.ask(json!({"type":"prompt","text":text}));
        assert_eq!(accepted["type"], "accepted", "{accepted}");
        self.wait("done");
        let history = self.ask(json!({"type":"history"}));
        let messages = history["messages"].as_array().unwrap();
        let line = messages.iter().rfind(|m| m["text"] == text);
        line.unwrap()["seq"].as_u64().unwrap()
    }

    fn shorten(&mut self) {
        self.id += 1;
        let request = json!({"type":"shorten","id":self.id,"words":"Keep the task."});
        writeln!(self.input.as_mut().unwrap(), "{request}").unwrap();
        self.wait("shortened");
    }

    fn close(mut self) {
        drop(self.input.take());
        assert!(self.child.wait().unwrap().success());
    }
}

impl Drop for Rpc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
