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
        Self::session("view", root, gateway, engines)
    }

    fn session(name: &str, root: &Path, gateway: &Gateway, engines: &str) -> Self {
        let mut child = support::binary()
            .current_dir(root)
            .env("PSYCHE_HOME", root.join("home"))
            .env("PSYCHE_PRESET", "coding")
            .env_remove("PSYCHE_APPROVALS")
            .env("PSYCHE_ENGINES", engines)
            .env("PSYCHE_FORMAT", "openai-responses")
            .env("PSYCHE_ADAPTATION", "2")
            .env("PSYCHE_CONTEXT_WINDOW", "20000")
            .env("ICARUS_BASE_URL", gateway.base_url())
            .env("ICARUS_API_KEY", "fixture-only")
            .args(["rpc", "--session", name, "--model", "fixture"])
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

/// The answer of `engine_status` in the request that carried it to the model.
fn status_in(request: &Value) -> Value {
    let output = request["input"].as_array().unwrap().iter().rev();
    let output = output
        .filter(|item| item["type"] == "function_call_output")
        .find_map(|item| item["output"].as_str())
        .unwrap();
    let (from, to) = (output.find('{').unwrap(), output.rfind('}').unwrap());
    serde_json::from_str(&output[from..=to]).unwrap()
}

#[test]
fn engine_status_tells_the_model_what_the_screen_shows_and_changes_nothing() {
    let root = tempfile::tempdir().unwrap();
    let asks = |id: &str| reply(&[call(id, "engine_status", &json!({}))]);
    let gateway = Gateway::new(vec![
        reply(&[text("My jars are noted")]),
        reply(&[call(
            "d",
            "delegate",
            &json!({"name":"counter","task":"Count jars","tools":["read"]}),
        )]),
        reply(&[text("Counted")]),
        asks("s1"),
        reply(&[text("All seen")]),
        asks("s2"),
        reply(&[text("Seen again")]),
    ]);
    let mut core = Core::open(root.path(), &gateway, "moirai,pieria");
    core.send(&json!({"type":"prompt","id":1,"text":"My jars are blue"}));
    core.until(|event| event["type"] == "done");
    // An ordinary turn offers the tool and says nothing about the engines.
    let first = gateway.requests()[0].clone();
    let offered = first["tools"].as_array().unwrap().iter();
    let offered: Vec<_> = offered.filter(|t| t["name"] == "engine_status").collect();
    assert_eq!(offered.len(), 1);
    assert_eq!(offered[0]["parameters"]["properties"], json!({}));
    assert!(!first["input"].to_string().contains("engine"), "{first}");

    core.send(&json!({"type":"prompt","id":2,"text":"Count them and tell how your engines are"}));
    core.until(|event| event["type"] == "tool_started" && event["tool"] == "engine_status");
    // A read needs no answer from anybody.
    let events = core.until(|event| event["type"] == "done");
    assert!(of(&events, "permission").is_empty());
    let requests = gateway.requests();
    let told = status_in(&requests[4]);
    let shown = core.ask(&json!({"type":"debug","id":3}));
    let spent = core.ask(&json!({"type":"status","id":4}))["tally"].clone();
    // Each engine goes by its name, also one that is off.
    assert_eq!(told["Clotho"], "off", "{told}");
    assert_eq!(told["Lachesis"]["state"], "active");
    assert_eq!(told["Lachesis"]["rules_applied"], shown["pieria"]["rules"]);
    assert_eq!(told["Lachesis"]["corrections"], "on");
    assert_eq!(told["Lachesis"]["messages_read"], 2);
    assert_eq!(told["Lachesis"]["corrections_noticed"], 0);
    assert_eq!(told["Atropos"]["model"], shown["moirai"]["model"]);
    assert_eq!(told["Atropos"]["steps_done"], shown["moirai"]["done"]);
    // One turn had ended when the model asked. Two have now.
    assert_eq!(told["Atropos"]["turns_pending"], 1);
    assert_eq!(shown["moirai"]["pending"], 2);
    let icarus = &told["Icarus"];
    assert_eq!(icarus["model"], "fixture");
    // It counts the call that asked, and not the one after it.
    assert_eq!(icarus["context_tokens"], 1050);
    assert_eq!(
        (&icarus["context_percent"], &icarus["cache_percent"]),
        (&json!(5), &json!(80))
    );
    assert_eq!(
        (&icarus["output_tokens"], &spent["output"]),
        (&json!(150), &json!(200))
    );
    assert_eq!(icarus["workers_running"], json!([]));
    let worker = &icarus["workers_finished"][0];
    assert_eq!(
        (&worker["name"], &worker["result"]),
        (&json!("counter"), &json!("done"))
    );
    assert!(
        worker["session"]
            .as_str()
            .unwrap()
            .starts_with("child-counter-")
    );

    // Looking leaves the engines, the settings and the rules as they were.
    let seat = || std::fs::read_to_string(root.path().join("home/sessions/engines.json"));
    let settled = |core: &mut Core, id: u64| {
        let mut seen = core.ask(&json!({"type":"debug","id":id}));
        let pieria = seen["pieria"].as_object_mut().unwrap();
        // Each message is read, whatever the model looks at.
        for read in ["messages", "waiting", "latest", "failures", "reason"] {
            pieria.remove(read);
        }
        (
            pieria.clone(),
            core.ask(&json!({"type":"rules","id":id + 1}))["rules"].clone(),
        )
    };
    let before = settled(&mut core, 5);
    core.send(&json!({"type":"prompt","id":7,"text":"Look once more"}));
    core.until(|event| event["type"] == "done");
    assert_eq!(settled(&mut core, 8), before);
    assert_eq!(
        status_in(gateway.requests().last().unwrap())["Atropos"]["turns_pending"],
        2
    );
    // Neither the answer nor the storage behind it holds the key.
    let all = Value::Array(gateway.requests()).to_string();
    assert!(!all.contains("fixture-only") && !all.contains(&gateway.base_url()));
    assert!(!seat().unwrap_or_default().contains("engine_status"));
    core.close();
}

#[test]
fn an_engine_that_keeps_giving_up_brings_one_line_and_nothing_else_does() {
    let root = tempfile::tempdir().unwrap();
    let gateway = Gateway::new(vec![
        reply(&[text("Hello")]),
        reply(&[call("s", "engine_status", &json!({}))]),
        reply(&[text("Memory is behind")]),
    ]);
    let mut core = Core::open(root.path(), &gateway, "moirai,pieria");
    core.send(&json!({"type":"prompt","id":1,"text":"Hello"}));
    core.until(|event| event["type"] == "done");
    core.close();
    let seat = root.path().join("home/sessions/engines.json");
    let mut state: Value = serde_json::from_slice(&std::fs::read(&seat).unwrap()).unwrap();
    state["engines"]["moirai"]["consecutive"] =
        json!([{"owner":["psyche","local","core"],"keys":["form/1","form/2"]}]);
    std::fs::write(&seat, state.to_string()).unwrap();

    let mut core = Core::open(root.path(), &gateway, "moirai,pieria");
    let line = "Atropos gave up on its last 2 steps";
    let seen = core.ask(&json!({"type":"debug","id":1}));
    assert!(
        seen["advisory"].as_str().unwrap().starts_with(line),
        "{seen}"
    );
    core.send(&json!({"type":"prompt","id":2,"text":"Is your memory well?"}));
    core.until(|event| event["type"] == "done");
    let requests = gateway.requests();
    // The turn itself carries no word about it. Only the answer to the call does.
    assert!(!requests[1].to_string().contains("gave up"));
    let told = status_in(&requests[2]);
    assert!(
        told["advisory"].as_str().unwrap().starts_with(line),
        "{told}"
    );
    core.close();
}

#[test]
fn progress_reaches_the_screen_while_the_run_goes_on() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("plum.txt"), "ripe").unwrap();
    let (go, gate) = mpsc::channel::<()>();
    let gateway = Gateway::routed(2, move |bytes| {
        let sent = String::from_utf8_lossy(bytes);
        Some(if sent.contains("function_call_output") {
            gate.recv().unwrap();
            reply(&[text("Ripe.")])
        } else {
            let mut note = text("Reading the plum file first.");
            note["phase"] = json!("commentary");
            reply(&[
                json!({"type":"reasoning","id":"rs_1","encrypted_content":"x",
                    "summary":[{"type":"summary_text","text":"private thought"}]}),
                note,
                call("c", "read", &json!({"path":"plum.txt"})),
            ])
        })
    });
    let mut core = Core::open(root.path(), &gateway, "none");
    core.send(&json!({"type":"prompt","id":1,"text":"Is it ripe?"}));
    // The gateway still holds the answer here.
    let events = core.until(|event| event["type"] == "tool_ended");
    let kinds: Vec<_> = events
        .iter()
        .filter_map(|e| e["type"].as_str())
        .filter(|kind| *kind != "usage")
        .collect();
    assert_eq!(
        kinds,
        ["accepted", "progress", "tool_started", "tool_ended"],
        "{events:?}"
    );
    assert_eq!(
        of(&events, "progress")[0]["text"],
        "Reading the plum file first."
    );
    assert_eq!(of(&events, "tool_started")[0]["about"], "plum.txt");
    assert!(!format!("{events:?}").contains("private thought"));
    go.send(()).unwrap();
    let events = core.until(|event| event["type"] == "done");
    assert_eq!(events.last().unwrap()["answer"], "Ripe.");
    assert!(of(&events, "progress").is_empty());
    let history = core.ask(&json!({"type":"history","id":2}));
    assert!(!history.to_string().contains("Reading the plum"));
    core.close();
}

#[test]
fn debug_reports_the_engines_that_run_here_and_keeps_an_open_question() {
    let root = tempfile::tempdir().unwrap();
    let gateway = Gateway::new((0..3).map(|_| reply(&[text("Noted")])).collect());
    // Memory reads a conversation that is over at once, and an open one later.
    let mut earlier = Core::session("earlier", root.path(), &gateway, "none");
    earlier.send(&json!({"type":"prompt","id":1,"text":"My shelf is oak"}));
    earlier.until(|event| event["type"] == "done");
    earlier.close();
    let mut core = Core::open(root.path(), &gateway, "moirai,pieria");
    let seen = core.ask(&json!({"type":"debug","id":1}));
    assert_eq!(seen["moirai"]["pending"], 0);
    assert!(seen["moirai"]["model"].is_string());
    assert!(
        seen["pieria"].is_object() && seen.get("cradle").is_none(),
        "{seen}"
    );
    for (id, text) in [
        (2, "My jars are blue"),
        (3, "My room number is 4417 or 5528."),
    ] {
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
    // One refusal is retried without a word about it.
    assert!(waiting.get("advisory").is_none(), "{waiting}");
    assert!(waiting["moirai"]["pending"].as_u64() > Some(0), "{waiting}");
    assert!(waiting["moirai"]["reason"].is_string(), "{waiting}");
    assert!(waiting["moirai"]["latest"]["step"].is_string(), "{waiting}");
    core.send(&json!({"type":"prompt","id":500,"text":"Don't keep my room number."}));
    let question = core.until(|event| event["type"] == "forget_question");
    let question = question.last().unwrap();
    assert!(question["proposed"].is_u64(), "{question}");
    // A screen that looks at the engines does not take the question back.
    core.ask(&json!({"type":"debug","id":501}));
    core.ask(&json!({"type":"status","id":502}));
    let answer = core.ask(&json!({"type":"prompt","id":503,"text":"no"}));
    assert_eq!(answer["type"], "forget_cancelled", "{answer}");
}

#[test]
fn a_replay_keeps_two_workers_apart_when_the_provider_reuses_a_call_id() {
    let root = tempfile::tempdir().unwrap();
    // The parent's three requests and one from each worker.
    let gateway = Gateway::routed(5, |bytes| {
        let sent = String::from_utf8_lossy(bytes);
        let delegate = |name: &str| call("same", "delegate", &json!({"name":name,"task":name}));
        Some(reply(&[if !sent.contains("Two steps") {
            text("Measured")
        } else {
            match sent.matches("\"function_call_output\"").count() {
                0 => delegate("east"),
                1 => delegate("west"),
                _ => text("Both done"),
            }
        }]))
    });
    let mut core = Core::open(root.path(), &gateway, "none");
    core.send(&json!({"type":"prompt","id":1,"text":"Two steps"}));
    let sessions = |events: &[Value]| -> Vec<_> {
        let ended = of(events, "child_ended").into_iter();
        ended
            .map(|e| (e["name"].clone(), e["session"].clone()))
            .collect()
    };
    let live = sessions(&core.until(|event| event["type"] == "done"));
    assert_eq!(live.len(), 2);
    assert_ne!(live[0].1, live[1].1);
    core.send(&json!({"type":"replay","id":2,"after":0}));
    let replayed = core.until(|event| event["id"] == 2);
    assert_eq!(sessions(&replayed), live);
    core.close();
}

/// No count of steps ends an answer, but one that only ever fails does not go on for good.
#[test]
fn an_endless_row_of_failures_ends_the_answer_and_the_next_message_goes_on() {
    let root = tempfile::tempdir().unwrap();
    let mut asked = 0;
    let gateway = Gateway::routed(80, move |sent| {
        if String::from_utf8_lossy(sent).contains("No more plums") {
            return Some(reply(&[text("Left")]));
        }
        asked += 1;
        let missing = json!({"path":format!("missing-{asked}.txt")});
        Some(reply(&[call(&format!("c{asked}"), "read", &missing)]))
    });
    let mut core = Core::open(root.path(), &gateway, "none");
    core.send(&json!({"type":"prompt","id":1,"text":"Find the plum"}));
    let events = core.until(|event| event["type"] == "error");
    let error = events.last().unwrap();
    assert_eq!(error["code"], "endless_failures", "{error}");
    assert!(
        error["cause"]
            .as_str()
            .unwrap()
            .contains("50 steps all failed")
    );
    assert!(of(&events, "done").is_empty());
    assert_eq!(gateway.requests().len(), 50);
    core.send(&json!({"type":"prompt","id":2,"text":"No more plums"}));
    let events = core.until(|event| event["type"] == "done");
    let told = events
        .iter()
        .any(|event| event.to_string().contains("Left"));
    assert!(told, "{events:?}");
    core.close();
}

/// A repeatable choice, the same for every run of a case.
fn pick(seed: &mut u64, of: u64) -> u64 {
    *seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
    (*seed >> 33) % of
}

/// Whatever the workers were and however often the provider used a call ID again, a replay
/// tells what the screen saw, also once the conversation opens again.
#[test]
fn any_replay_tells_the_same_before_and_after_the_conversation_opens_again() {
    let cases = (1..=6_u64).map(|case| {
        std::thread::spawn(move || {
            let mut seed = case;
            // Each message asks for one to three workers, with one of two call IDs each.
            let messages: Vec<Vec<Value>> = (0..2)
                .map(|at| {
                    let steps = 1 + pick(&mut seed, 3);
                    let step = |step| {
                        let name = format!("worker-{at}-{step}");
                        let id = ["same", "other"][pick(&mut seed, 2) as usize];
                        call(id, "delegate", &json!({"name":name,"task":name}))
                    };
                    (0..steps).map(step).chain([text("All done")]).collect()
                })
                .collect();
            let workers = messages.iter().map(|steps| steps.len() - 1).sum::<usize>();
            let mut steps = messages.clone().into_iter().flatten();
            let root = tempfile::tempdir().unwrap();
            let gateway = Gateway::routed(2 * workers + messages.len(), move |bytes| {
                let own = String::from_utf8_lossy(bytes).contains("Run an errand");
                let item = own.then(|| steps.next().unwrap());
                Some(reply(&[item.unwrap_or_else(|| text("Measured"))]))
            });
            let ended = |events: &[Value]| -> Vec<_> {
                let ended = of(events, "child_ended").into_iter();
                ended
                    .map(|e| [&e["seq"], &e["name"], &e["session"]].map(Clone::clone))
                    .collect()
            };
            let replay = |core: &mut Core| {
                core.send(&json!({"type":"replay","id":50,"after":0}));
                let mut events = core.until(|event| event["id"] == 50);
                events.pop();
                events
            };
            let mut core = Core::open(root.path(), &gateway, "none");
            let mut live = Vec::new();
            for id in 1..=messages.len() {
                core.send(&json!({"type":"prompt","id":id,"text":"Run an errand"}));
                live.extend(core.until(|event| event["type"] == "done"));
            }
            let first = replay(&mut core);
            assert_eq!(ended(&live).len(), workers, "case {case}");
            assert_eq!(ended(&first), ended(&live), "case {case}");
            core.close();
            for _ in 0..2 {
                let mut core = Core::open(root.path(), &gateway, "none");
                assert_eq!(replay(&mut core), first, "case {case}");
                core.close();
            }
        })
    });
    for case in cases.collect::<Vec<_>>() {
        case.join().unwrap();
    }
}
