// SPDX-License-Identifier: AGPL-3.0-only
//! The installed program with an app for the desktop. A short script answers as the app of a
//! product does, so this runs on every system.
#[path = "stop_work/rpc.rs"]
#[expect(dead_code)]
mod rpc;
mod support;

use psys_types::Format;
use rpc::{Rpc, reply};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering::SeqCst},
    time::{Duration, Instant},
};
use support::Gateway;

/// One window with a field. It writes down each act, and holds the one that says "slowly" until
/// it is told to stop or the person comes.
const APP: &str = r#"
import json, os, sys, threading
root, lock, count, held = sys.argv[1], threading.Lock(), 0, None
def say(line):
    with lock: print(json.dumps(line), flush=True)
def note(line):
    with open(os.path.join(root, "acts"), "a") as f: f.write(json.dumps(line) + "\n")
def watch():
    global count, held
    while True:
        try: open(os.path.join(root, "moved")).read()
        except FileNotFoundError: threading.Event().wait(0.01); continue
        os.remove(os.path.join(root, "moved"))
        count += 1
        say({"event": "person", "count": count})
threading.Thread(target=watch, daemon=True).start()
for line in sys.stdin:
    ask = json.loads(line)
    answer = {"id": ask["id"]}
    kind = ask["ask"]
    if kind == "hello":
        answer["ok"] = {"version": 1, "permissions": {"accessibility": True, "capture": False, "person": True}}
    elif kind == "windows":
        answer["ok"] = [{"id": 7, "app": "app.harbor.notes", "app_name": "Notes", "pid": 9,
            "title": "Ferry", "focused": True, "minimized": False}]
    elif kind == "look":
        answer["ok"] = {"title": "Ferry", "scrolled": 0, "unread": [], "elements": [
            {"id": "f1", "depth": 0, "role": "AXTextField", "description": "Note", "value": "Monday"}]}
    elif kind == "act":
        note(ask["act"])
        if ask["act"].get("text") == "slowly":
            held = ask["id"]
            continue
        answer["ok"] = {"dialog": None}
    elif kind == "stop":
        # A key that is down still comes up.
        threading.Event().wait(0.3)
        note({"stopped": ask["of"] == held})
        say({"id": ask["of"], "error": {"kind": "yielded", "begun": True}})
        answer["ok"] = True
    else:
        answer["ok"] = {"dialog": None}
    say(answer)
"#;

struct Here {
    temp: tempfile::TempDir,
}

impl Here {
    fn new() -> Self {
        let here = Self {
            temp: tempfile::tempdir().unwrap(),
        };
        fs::create_dir(here.root().join("work")).unwrap();
        fs::write(here.root().join("app.py"), APP).unwrap();
        here
    }

    fn root(&self) -> &Path {
        self.temp.path()
    }

    /// The way that `connections.json` names the app.
    fn connect(&self) {
        let python = std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .map(|folder| folder.join("python3"))
            .find(|file| file.exists())
            .unwrap();
        let args: [PathBuf; 2] = [self.root().join("app.py"), self.root().into()];
        let named = json!({"desktop":{"program":python,"args":args}});
        fs::write(self.root().join("connections.json"), named.to_string()).unwrap();
    }

    fn talk(&self, gateway: &Gateway) -> Rpc {
        let mut command = support::binary();
        command
            .current_dir(self.root().join("work"))
            // What a new installation does, where ordinary work needs no question.
            .env_remove("PSYCHE_PRESET")
            .env("PSYCHE_HOME", self.root())
            .env("PSYCHE_APPROVALS", "workspace")
            .env("PSYCHE_ENGINES", "none")
            .env("PSYCHE_FORMAT", Format::Responses.name())
            .env("ICARUS_BASE_URL", gateway.base_url())
            .env("ICARUS_API_KEY", "fixture-only")
            .args(["rpc", "--session", "desk", "--model", "fixture"]);
        let rpc = Rpc::spawn(&mut command);
        rpc.until("ready");
        rpc
    }

    fn acts(&self) -> Vec<Value> {
        let text = fs::read_to_string(self.root().join("acts")).unwrap_or_default();
        text.lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn until(&self, holds: impl Fn(&Self) -> bool) {
        let end = Instant::now() + Duration::from_secs(10);
        while !holds(self) {
            assert!(Instant::now() < end, "{:?}", self.acts());
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn calls(asks: &[Value]) -> Gateway {
    let asks = asks.iter().enumerate();
    let mut replies: Vec<_> = asks
        .map(|(n, ask)| {
            let call = (&*format!("call-{n}"), "desktop", ask.clone());
            reply(Format::Responses, Some(call))
        })
        .collect();
    replies.push(reply(Format::Responses, None));
    Gateway::new(replies)
}

/// What the model was told for each call.
fn answers(gateway: &Gateway) -> Vec<String> {
    let last = gateway.requests().pop().unwrap();
    let items = last["input"].as_array().unwrap().iter();
    items
        .filter(|item| item["type"] == "function_call_output")
        .map(|item| item["output"].to_string())
        .collect()
}

fn offered(gateway: &Gateway) -> bool {
    let first = gateway.requests().swap_remove(0);
    let tools = first["tools"].as_array().unwrap().iter();
    tools.into_iter().any(|tool| tool["name"] == "desktop")
}

#[test]
fn the_model_sees_the_windows_and_writes_in_them_without_a_question() {
    let here = Here::new();
    here.connect();
    let write = json!({"act":"type","text":"화요일 배","into":"f1","replace":true});
    let gateway = calls(&[
        json!({"do":"windows","window":null}),
        json!({"do":"look","window":7}),
        json!({"do":"act","window":7,"act":write}),
        json!({"do":"focus","window":7}),
    ]);
    let mut rpc = here.talk(&gateway);
    rpc.prompt("Write down the ferry.");
    // `until` refuses a question.
    rpc.until("done");
    assert!(offered(&gateway));
    let [windows, look, act, focus] = answers(&gateway).try_into().unwrap();
    assert!(
        windows.contains("Ferry") && windows.contains("app.harbor.notes"),
        "{windows}"
    );
    assert!(windows.contains("System Settings"), "{windows}");
    assert!(look.contains("f1") && look.contains("Monday"), "{look}");
    assert!(
        act.contains("done") && focus.contains("done"),
        "{act} {focus}"
    );
    let [acted] = here.acts().try_into().unwrap();
    assert_eq!(
        (&acted["text"], &acted["into"]),
        (&json!("화요일 배"), &json!("f1"))
    );
}

#[test]
fn the_agent_lets_go_when_the_app_or_the_client_sees_the_person() {
    for told_by_client in [false, true] {
        let here = Here::new();
        here.connect();
        let slow = json!({"do":"act","window":7,"act":{"act":"type","text":"slowly"}});
        let next = json!({"do":"act","window":7,"act":{"act":"press","key":"Enter"}});
        let gateway = calls(&[slow, next]);
        let mut rpc = here.talk(&gateway);
        rpc.prompt("Write slowly.");
        here.until(|here| here.acts().len() == 1);
        let start = Instant::now();
        if told_by_client {
            rpc.send(json!({"type":"person_input","id":2}));
            rpc.until("person_input");
        } else {
            fs::write(here.root().join("moved"), "").unwrap();
        }
        here.until(|here| here.acts().contains(&json!({"stopped":true})));
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "{:?}",
            start.elapsed()
        );
        // Part of the text has gone out, and the next key does not follow it while the person
        // is there. They stay until then, however slow this computer is.
        let over = AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while !over.load(SeqCst) && start.elapsed() < Duration::from_secs(60) {
                    fs::write(here.root().join("moved"), "").unwrap();
                    std::thread::sleep(Duration::from_millis(200));
                }
            });
            rpc.until("done");
            over.store(true, SeqCst);
        });
        let [slow, next] = answers(&gateway).try_into().unwrap();
        assert!(slow.contains("Look before you repeat it"), "{slow}");
        assert!(next.contains("the person is using"), "{next}");
        assert_eq!(here.acts().len(), 2, "{:?}", here.acts());
    }
}

#[test]
fn nothing_about_the_desktop_is_offered_until_an_app_is_named() {
    let here = Here::new();
    let gateway = calls(&[]);
    let mut rpc = here.talk(&gateway);
    rpc.prompt("Hello.");
    rpc.until("done");
    assert!(!offered(&gateway));
    // It is no error to have no screen to let go of.
    rpc.send(json!({"type":"person_input","id":2}));
    rpc.until("person_input");
}

#[test]
fn a_stop_is_told_only_after_the_app_has_ended_its_input() {
    let here = Here::new();
    here.connect();
    let slow = json!({"do":"act","window":7,"act":{"act":"type","text":"slowly"}});
    let gateway = calls(&[slow]);
    let mut rpc = here.talk(&gateway);
    let run = rpc.prompt("Write slowly.");
    here.until(|here| here.acts().len() == 1);
    rpc.send(json!({"type":"stop","id":2,"run":run}));
    rpc.until("stopped");
    assert!(
        here.acts().contains(&json!({"stopped":true})),
        "{:?}",
        here.acts()
    );
    rpc.finish(130);
}
