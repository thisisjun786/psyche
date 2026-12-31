// SPDX-License-Identifier: AGPL-3.0-only
//! What a screen learns about a run while it goes on: its workers, its words on
//! the way, its tokens and the background engines.
#[allow(dead_code)]
mod support;

use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, Stdio},
    sync::mpsc,
    time::Duration,
};
use support::Gateway;

fn reply(items: &[Value]) -> String {
    let usage = json!({"input_tokens":1000,"input_tokens_details":{"cached_tokens":800},
        "output_tokens":50});
    let event = json!({"type":"response.completed","response":{"output":items,"usage":usage}});
    format!("data: {event}\n\n")
}

fn text(words: &str) -> Value {
    json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":words}]})
}

fn call(id: &str, name: &str, arguments: &Value) -> Value {
    json!({"type":"function_call","call_id":id,"name":name,"arguments":arguments.to_string()})
}

struct Core {
    child: Child,
    events: mpsc::Receiver<Value>,
}

impl Core {
    fn open(root: &Path, gateway: &Gateway, engines: &str) -> Self {
        let mut child = support::binary()
            .current_dir(root)
            .env("PSYCHE_HOME", root.join("home"))
            .env("PSYCHE_PRESET", "coding")
            .env("PSYCHE_ENGINES", engines)
            .env("PSYCHE_FORMAT", "openai-responses")
            .env("PSYCHE_CONTEXT_WINDOW", "20000")
            .env("ICARUS_BASE_URL", gateway.base_url())
            .env("ICARUS_API_KEY", "fixture-only")
            .args(["rpc", "--session", "view", "--model", "fixture"])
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
        let mut core = Self { child, events };
        core.until(|event| event["type"] == "ready");
        core
    }

    fn send(&mut self, request: &Value) {
        writeln!(self.child.stdin.as_mut().unwrap(), "{request}").unwrap();
    }

    /// Every event up to the wanted one, which comes last.
    fn until(&mut self, wanted: impl Fn(&Value) -> bool) -> Vec<Value> {
        let mut seen = Vec::new();
        loop {
            let event = self.events.recv_timeout(Duration::from_secs(20));
            seen.push(event.unwrap_or_else(|_| panic!("missing after {seen:?}")));
            if wanted(seen.last().unwrap()) {
                return seen;
            }
        }
    }

    fn ask(&mut self, request: &Value) -> Value {
        self.send(request);
        let id = &request["id"];
        self.until(|event| event["id"] == *id).pop().unwrap()
    }

    fn close(mut self) {
        self.ask(&json!({"type":"close","id":99}));
        assert!(self.child.wait().unwrap().success());
    }
}

fn of<'a>(events: &'a [Value], kind: &str) -> Vec<&'a Value> {
    events.iter().filter(|e| e["type"] == kind).collect()
}

#[test]
fn a_screen_follows_workers_words_and_tokens_without_reading_the_journal() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("plum.txt"), "ripe").unwrap();
    // The first request of the second message holds until both words are accepted.
    let (held, holding) = mpsc::channel();
    let (go, gate) = mpsc::channel();
    let delegate =
        |id: &str, name: &str, task: &str| call(id, "delegate", &json!({"name":name,"task":task}));
    let gateway = Gateway::routed(7, move |bytes| {
        let sent = String::from_utf8_lossy(bytes);
        Some(if sent.contains("Second question") {
            if sent.contains("Then rest") {
                reply(&[text("Rested")])
            } else if sent.contains("Turn left") {
                reply(&[text("Turned")])
            } else {
                held.send(()).unwrap();
                gate.recv().unwrap();
                // The core has hung up on this one.
                return None;
            }
        } else if sent.contains("function_call_output") && sent.contains("Count jars") {
            // Both workers have reported to the parent, or one has read the file.
            reply(&[text(if sent.contains("\"delegate\"") {
                "Both done"
            } else {
                "Counted"
            })])
        } else if sent.contains("Two jobs") {
            reply(&[
                delegate("a", "counter", "Count jars\nand   report"),
                delegate("b", "waiter", "Wait"),
            ])
        } else if sent.contains("Count jars") {
            reply(&[call("ls", "read", &json!({"path":"plum.txt"}))])
        } else {
            reply(&[text("Waited")])
        })
    });
    let mut core = Core::open(root.path(), &gateway, "none");
    let status = core.ask(&json!({"type":"status","id":1}));
    assert_eq!(status["model"], "fixture");
    assert_eq!(status["window"], 20000);
    assert_eq!(status["tally"]["context"], 0);

    core.send(&json!({"type":"prompt","id":2,"text":"Two jobs"}));
    let events = core.until(|event| event["type"] == "done");
    let names = |kind| -> Vec<_> {
        let mut names: Vec<_> = of(&events, kind)
            .iter()
            .map(|e| (e["call"].clone(), e["name"].clone()))
            .collect();
        names.sort_by_key(|(call, _)| call.to_string());
        names
    };
    let both = [
        (json!("a"), json!("counter")),
        (json!("b"), json!("waiter")),
    ];
    assert_eq!(names("child_started"), both);
    assert_eq!(names("child_ended"), both);
    let started = of(&events, "child_started");
    assert!(started.iter().any(|e| e["task"] == "Count jars and report"));
    assert!(
        of(&events, "child_ended")
            .iter()
            .all(|e| e["outcome"] == "done")
    );
    let does: Vec<_> = of(&events, "child_activity")
        .iter()
        .map(|e| (e["call"].clone(), e["tool"].clone()))
        .collect();
    assert_eq!(
        does,
        [(json!("a"), json!("read")), (json!("a"), Value::Null)]
    );
    // The first message of a run is no steer.
    assert!(of(&events, "placed").is_empty());
    let status = core.ask(&json!({"type":"status","id":3}));
    // Two calls of its own. The workers' calls are theirs.
    assert_eq!(status["tally"]["read"], 1600);
    assert_eq!(status["tally"]["plain"], 400);
    assert_eq!(status["tally"]["output"], 100);
    assert_eq!(status["tally"]["context"], 1050);

    core.send(&json!({"type":"prompt","id":4,"text":"Second question"}));
    let run = core
        .until(|event| event["type"] == "accepted")
        .pop()
        .unwrap()["run"]
        .clone();
    holding.recv_timeout(Duration::from_secs(20)).unwrap();
    let words = |id: u64, when: &str, text: &str| json!({"type":"words","id":id,"run":run,"when":when,"text":text});
    core.send(&words(5, "follow", "Then rest"));
    core.send(&words(6, "interrupt", "Turn left"));
    let accepted = core.until(|event| event["id"] == 6);
    let accepted = of(&accepted, "accepted");
    let (follow, steer) = (&accepted[0]["message"], &accepted[1]["message"]);
    go.send(()).unwrap();
    let events = core.until(|event| event["type"] == "done");
    // The steer goes first. Its answer is shown once the whole run is safe.
    let order: Vec<_> = events
        .iter()
        .filter_map(|event| match event["type"].as_str()? {
            "placed" => Some(event["message"].clone()),
            "text" => Some(event["text"].clone()),
            "answered" => Some(json!([event["before"], event["text"]])),
            _ => None,
        })
        .collect();
    assert_eq!(
        order,
        [
            steer.clone(),
            follow.clone(),
            json!("Rested"),
            json!([follow, "Turned"])
        ]
    );
    assert_eq!(events.last().unwrap()["answer"], "Rested");
    let follow_seq = of(&events, "placed")[1]["seq"].clone();
    let before = core.ask(&json!({"type":"status","id":7}))["tally"].clone();
    core.close();

    // A session that opens again knows what it has spent.
    let mut core = Core::open(root.path(), &gateway, "none");
    assert_eq!(core.ask(&json!({"type":"status","id":1}))["tally"], before);
    // A replay from after the follow-up still brings the answer before it.
    core.send(&json!({"type":"replay","id":3,"after":follow_seq}));
    let replayed = core.until(|event| event["type"] == "replayed");
    assert!(of(&replayed, "placed").is_empty(), "{replayed:?}");
    assert_eq!(of(&replayed, "answered")[0]["text"], "Turned");
    let engines = core.ask(&json!({"type":"debug","id":2}));
    assert_eq!(engines, json!({"type":"debug","id":2}));
    core.close();
}

#[test]
fn debug_reports_the_engines_that_run_here_and_keeps_an_open_question() {
    let root = tempfile::tempdir().unwrap();
    let gateway = Gateway::new(vec![reply(&[text("Noted")]), reply(&[text("Noted")])]);
    let mut core = Core::open(root.path(), &gateway, "moirai,pieria");
    let seen = core.ask(&json!({"type":"debug","id":1}));
    assert_eq!(seen["moirai"]["pending"], 0);
    assert!(seen["moirai"]["model"].is_string());
    assert!(
        seen["pieria"].is_object() && seen.get("cradle").is_none(),
        "{seen}"
    );
    for (id, text) in [(2, "My jars are blue"), (3, "Two jars are red")] {
        core.send(&json!({"type":"prompt","id":id,"text":text}));
        core.until(|event| event["type"] == "done");
    }
    // The gateway refuses Moirai's own request, so its work stays open.
    let mut id = 4;
    let waiting = loop {
        let seen = core.ask(&json!({"type":"debug","id":id}));
        if seen["moirai"]["state"] == "waiting" {
            break seen;
        }
        id += 1;
        assert!(id < 400, "{seen}");
        std::thread::sleep(Duration::from_millis(25));
    };
    assert!(waiting["moirai"]["pending"].as_u64() > Some(0), "{waiting}");
    assert!(waiting["moirai"]["reason"].is_string(), "{waiting}");
    assert!(waiting["moirai"]["latest"]["step"].is_string(), "{waiting}");
    let question = core.ask(&json!({"type":"prompt","id":500,"text":"Forget my jars"}));
    assert_eq!(question["type"], "forget_question", "{question}");
    assert!(question["proposed"].is_u64(), "{question}");
    // A screen that looks at the engines does not take the question back.
    core.ask(&json!({"type":"debug","id":501}));
    core.ask(&json!({"type":"status","id":502}));
    let answer = core.ask(&json!({"type":"prompt","id":503,"text":"no"}));
    assert_eq!(answer["type"], "forget_cancelled", "{answer}");
}
