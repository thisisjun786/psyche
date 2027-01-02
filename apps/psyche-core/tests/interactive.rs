// SPDX-License-Identifier: AGPL-3.0-only
//! What a person at a screen gets on top of any other client: the answer while it
//! is written, also with every engine on, and a title for the conversation.
#[allow(dead_code)]
mod support;

use psys_mock_gateway::{MockGateway, Reply, Request};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, Command, Stdio},
    sync::{Mutex, mpsc},
    time::Duration,
};

const SMALL: &str = "deepseek-v4.1-flash-value";
const USUAL: &str = "deepseek-flash-latest";

fn command(root: &Path, gateway: &MockGateway) -> Command {
    let mut command = support::binary();
    command
        .current_dir(root)
        .env("PSYCHE_HOME", root.join("home"))
        .env("PSYCHE_PRESET", "coding")
        .env("PSYCHE_ENGINES", "none")
        .env("PSYCHE_FORMAT", "openai-responses")
        .env("PSYCHE_MODEL", "fixture")
        .env("ICARUS_BASE_URL", gateway.base_url())
        .env("ICARUS_API_KEY", "fixture-only");
    command
}

struct Core {
    child: Child,
    events: mpsc::Receiver<Value>,
    last: u64,
    /// Events that were passed over. A title and an answer come in either order.
    passed: Vec<Value>,
}

impl Core {
    fn spawn(command: &mut Command) -> Self {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        let (tx, events) = mpsc::channel();
        std::thread::spawn(move || {
            for line in output.lines().map_while(Result::ok) {
                if tx.send(serde_json::from_str(&line).unwrap()).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            events,
            last: 0,
            passed: Vec::new(),
        }
    }

    fn open(root: &Path, gateway: &MockGateway, interactive: bool) -> Self {
        let mut command = command(root, gateway);
        command.args(["rpc", "--session", "talk"]);
        if interactive {
            command.arg("--interactive");
        }
        Self::spawn(&mut command)
    }

    fn send(&mut self, mut request: Value) {
        self.last += 1;
        request["id"] = self.last.into();
        writeln!(self.child.stdin.as_mut().unwrap(), "{request}").unwrap();
    }

    /// Every event up to the wanted one, which comes last.
    fn until(&mut self, wanted: impl Fn(&Value) -> bool) -> Vec<Value> {
        if let Some(at) = self.passed.iter().position(&wanted) {
            return vec![self.passed.remove(at)];
        }
        let mut seen = Vec::new();
        loop {
            let event = self.events.recv_timeout(Duration::from_secs(20));
            seen.push(event.unwrap_or_else(|_| panic!("missing after {seen:?}")));
            if wanted(seen.last().unwrap()) {
                return seen;
            }
            self.passed.extend(seen.last().cloned());
        }
    }

    fn title(&mut self) -> String {
        let seen = self.until(|event| event["type"] == "session_title");
        seen.last().unwrap()["title"].as_str().unwrap().to_owned()
    }

    fn close(mut self) -> Vec<Value> {
        self.send(json!({"type":"close"}));
        let seen = self.until(|event| event["type"] == "closed");
        assert!(self.child.wait().unwrap().success());
        seen
    }
}

fn is(kind: &'static str) -> impl Fn(&Value) -> bool {
    move |event| event["type"] == kind
}

fn listed(root: &Path, gateway: &MockGateway) -> Value {
    let out = command(root, gateway)
        .args(["sessions", "--jsonl"])
        .output()
        .unwrap();
    serde_json::from_slice(&out.stdout).unwrap()
}

/// A request for a title names its schema.
fn asks_title(request: &Request) -> bool {
    request
        .body
        .to_string()
        .contains("Name a conversation for a list")
}

fn stream(text: &str) -> Reply {
    Reply::Stream(vec![text.into()], None)
}

fn refused() -> Reply {
    Reply::Status(400, r#"{"error":{"message":"no such model"}}"#.into())
}

#[test]
fn an_answer_appears_while_it_is_written_with_every_engine_on() {
    let root = tempfile::tempdir().unwrap();
    let (go, gate) = mpsc::channel();
    let gate = Mutex::new(Some(gate));
    let gateway = MockGateway::concurrent(move |request| {
        if request.body["model"] != "fixture" {
            return refused();
        }
        match gate.lock().unwrap().take() {
            Some(gate) => Reply::BetweenDeltas("Three ripe ".into(), gate, "plums".into()),
            None => refused(),
        }
    });
    let mut command = command(root.path(), &gateway);
    command.env("PSYCHE_ENGINES", "atropos,lachesis").args([
        "rpc",
        "--session",
        "talk",
        "--interactive",
    ]);
    let mut core = Core::spawn(&mut command);
    core.send(json!({"type":"prompt","text":"What is in the jar?"}));
    let seen = core.until(is("text"));
    assert_eq!(seen.last().unwrap()["text"], "Three ripe ");
    assert!(!seen.iter().any(is("done")));
    go.send(()).unwrap();
    let rest = core.until(is("done"));
    let more: String = rest.iter().filter_map(|e| e["text"].as_str()).collect();
    assert_eq!(more, "plums");
    assert_eq!(rest.last().unwrap()["answer"], "Three ripe plums");
    core.close();
}

#[test]
fn another_client_gets_the_text_only_once_it_is_released_and_no_title() {
    let root = tempfile::tempdir().unwrap();
    let (go, gate) = mpsc::channel();
    let gate = Mutex::new(Some(gate));
    let gateway = MockGateway::concurrent(move |_| match gate.lock().unwrap().take() {
        Some(gate) => Reply::BetweenDeltas("Three ripe ".into(), gate, "plums".into()),
        None => refused(),
    });
    let mut core = Core::open(root.path(), &gateway, false);
    core.send(json!({"type":"prompt","text":"What is in the jar?"}));
    core.until(is("accepted"));
    let early = core.events.recv_timeout(Duration::from_millis(700));
    assert!(early.is_err(), "{early:?}");
    go.send(()).unwrap();
    let seen = core.until(is("done"));
    let text: Vec<_> = seen.iter().filter(|e| is("text")(e)).collect();
    assert!(matches!(text[..], [one] if one["text"] == "Three ripe plums"));
    assert!(!core.close().iter().any(is("session_title")));
    assert!(!gateway.requests().iter().any(asks_title));
    assert_eq!(listed(root.path(), &gateway)["name"], Value::Null);
}

#[test]
fn a_title_stands_at_once_is_worded_by_the_small_model_and_survives_a_restart() {
    let root = tempfile::tempdir().unwrap();
    let (go, gate) = mpsc::channel();
    let gate = Mutex::new(Some(gate));
    let gateway = MockGateway::concurrent(move |request| {
        if !asks_title(request) {
            return stream("Done");
        }
        let gate = gate.lock().unwrap().take().expect("one title");
        Reply::Gated(vec![r#"{"title":"Harbour light repairs"}"#.into()], gate)
    });
    let mut core = Core::open(root.path(), &gateway, true);
    core.send(json!({"type":"prompt","text":"Mend the harbour lights. They flicker."}));
    assert_eq!(core.title(), "Mend the harbour lights");
    // The work never waits for the title.
    core.until(is("done"));
    go.send(()).unwrap();
    assert_eq!(core.title(), "Harbour light repairs");
    core.send(json!({"type":"prompt","text":"And the bell?"}));
    core.until(is("done"));
    core.close();
    let asked = gateway.requests();
    let asked: Vec<_> = asked.iter().filter(|r| asks_title(r)).collect();
    assert!(matches!(asked[..], [one] if one.body["model"] == SMALL));
    // The list of `/resume` and a session that opens again both have it.
    assert_eq!(
        listed(root.path(), &gateway)["name"],
        "Harbour light repairs"
    );
    let mut core = Core::open(root.path(), &gateway, true);
    assert_eq!(core.title(), "Harbour light repairs");

    // Without the message it is about, the title goes too.
    core.send(json!({"type":"history"}));
    let history = core.until(is("history")).pop().unwrap();
    let first = history["messages"][0]["seq"].clone();
    core.send(json!({"type":"forget","seq":first}));
    assert_eq!(core.title(), "And the bell?");
    core.close();
    let row = listed(root.path(), &gateway);
    assert_eq!(
        (&row["name"], &row["about"]),
        (&Value::Null, &json!("And the bell?"))
    );
}

#[test]
fn another_client_withdraws_the_title_too_and_hears_no_new_fields() {
    let root = tempfile::tempdir().unwrap();
    let gateway = MockGateway::concurrent(|request| {
        if asks_title(request) {
            return stream(r#"{"title":"Plum count"}"#);
        }
        let usage = json!({"input_tokens":1000,"output_tokens":50});
        Reply::Stream(vec!["Done".into()], Some(usage))
    });
    let open = |interactive: bool| {
        let mut command = command(root.path(), &gateway);
        command
            .env("PSYCHE_MODEL", "gpt-6.2-sol")
            .args(["rpc", "--session", "talk"])
            .args(interactive.then_some("--interactive"));
        Core::spawn(&mut command)
    };
    let tally = |core: &mut Core| {
        core.send(json!({"type":"status"}));
        core.until(is("status")).pop().unwrap()["tally"].clone()
    };
    let mut core = open(true);
    core.send(json!({"type":"prompt","text":"Count the plums"}));
    core.until(is("done"));
    while core.title() != "Plum count" {}
    assert_eq!(tally(&mut core)["cost"]["estimated"], true);
    core.close();
    assert_eq!(listed(root.path(), &gateway)["name"], "Plum count");

    let mut core = open(false);
    let plain = tally(&mut core);
    assert!(
        plain["output"].as_u64() > Some(0) && plain["cost"].is_null(),
        "{plain}"
    );
    core.send(json!({"type":"history"}));
    let history = core.until(is("history")).pop().unwrap();
    core.send(json!({"type":"forget","seq":history["messages"][0]["seq"]}));
    core.until(is("forgotten"));
    core.close();
    assert_eq!(listed(root.path(), &gateway)["name"], Value::Null);
}

#[test]
fn a_chosen_background_model_comes_first_and_a_failure_keeps_the_first_words() {
    for (chosen, wanted) in [
        (Some("tiny"), &["tiny"][..]),
        // The usual model stands behind the small one.
        (None, &[SMALL, USUAL][..]),
    ] {
        let root = tempfile::tempdir().unwrap();
        let gateway = MockGateway::concurrent(move |request| {
            if asks_title(request) {
                refused()
            } else {
                stream("Done")
            }
        });
        let open = || {
            let mut command = command(root.path(), &gateway);
            if let Some(model) = chosen {
                command.env("PSYCHE_BACKGROUND_MODEL", model);
            }
            command.args(["rpc", "--session", "talk", "--interactive"]);
            Core::spawn(&mut command)
        };
        let mut core = open();
        core.send(json!({"type":"prompt","text":"Count the plums"}));
        assert_eq!(core.title(), "Count the plums");
        core.until(is("done"));
        let tried = || {
            let asked = gateway.requests();
            let asked = asked.iter().filter(|r| asks_title(r));
            let models = asked.map(|r| r.body["model"].as_str().unwrap().to_owned());
            models.collect::<Vec<_>>()
        };
        for _ in 0..200 {
            if tried().len() >= wanted.len() {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert_eq!(tried(), wanted);
        assert!(!core.close().iter().any(is("session_title")));
        let row = listed(root.path(), &gateway);
        assert_eq!(
            (&row["name"], &row["about"]),
            (&Value::Null, &json!("Count the plums"))
        );
        assert_eq!(open().title(), "Count the plums");
    }
}

#[test]
fn a_name_that_the_person_chose_is_never_replaced() {
    let root = tempfile::tempdir().unwrap();
    let gateway = MockGateway::concurrent(|_| stream("Done"));
    let mut command = command(root.path(), &gateway);
    command.args([
        "rpc",
        "--session",
        "talk",
        "--name",
        "Mine",
        "--interactive",
    ]);
    let mut core = Core::spawn(&mut command);
    assert_eq!(core.title(), "Mine");
    core.send(json!({"type":"prompt","text":"Count the plums"}));
    assert!(!core.until(is("done")).iter().any(is("session_title")));
    core.close();
    assert!(!gateway.requests().iter().any(asks_title));
    assert_eq!(listed(root.path(), &gateway)["name"], "Mine");
    // Nor does it go with the first message, whoever withdraws that.
    for (interactive, text) in [(false, "Count the plums"), (true, "Then the pears")] {
        let mut core = Core::open(root.path(), &gateway, interactive);
        core.send(json!({"type":"prompt","text":"Then the pears"}));
        core.until(is("done"));
        core.send(json!({"type":"history"}));
        let history = core.until(is("history")).pop().unwrap();
        let mut messages = history["messages"].as_array().unwrap().iter();
        let first = messages.find(|message| message["role"] == "user").unwrap();
        assert_eq!(first["text"], text);
        core.send(json!({"type":"forget","seq":first["seq"]}));
        core.until(is("forgotten"));
        core.close();
        assert_eq!(listed(root.path(), &gateway)["name"], "Mine");
    }
}
