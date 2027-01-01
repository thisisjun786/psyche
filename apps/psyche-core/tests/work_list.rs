// SPDX-License-Identifier: AGPL-3.0-only
//! The model's own list of open work in the installed program: it holds an
//! early answer at most twice, never an ordinary one, and outlives summaries.
#[path = "stop_work/rpc.rs"]
#[expect(dead_code)]
mod rpc;
mod support;

use psys_types::{Entry, Format, Item, Owner, SessionKey};
use rpc::Rpc;
use serde_json::{Value, json};
use std::{fs, path::Path, process::Command};
use support::Gateway;

const HELD: &str = "The work listed as still open is not finished.";
const OPEN: &str = "Port the second table";

fn call(tool: &str, args: Value) -> String {
    rpc::reply(Format::Responses, Some(("call", tool, args)))
}

fn text(words: &str) -> String {
    let event = json!({"type":"response.completed","response":{"output":[{
        "type":"message","role":"assistant","content":[{"type":"output_text","text":words}]
    }]}});
    format!("data: {event}\n\n")
}

/// Two parts, of which the first is done.
fn list(second_done: bool) -> String {
    let items = json!([
        {"text":"Port the first table","done":true,"evidence":"Its test passes."},
        {"text":OPEN,"done":second_done,"evidence":"Its test fails."}
    ]);
    call("work_list", json!({ "items": items }))
}

fn read() -> String {
    call("read", json!({"path":"notes"}))
}

fn scene() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    fs::create_dir(&work).unwrap();
    fs::write(work.join("notes"), "tide\n").unwrap();
    root
}

/// The default coding agent, whose reads and edits ask nothing.
fn command(root: &Path, gateway: &Gateway) -> Command {
    let mut command = support::binary();
    command
        .env_remove("PSYCHE_PRESET")
        .env_remove("PSYCHE_APPROVALS")
        .current_dir(root.join("work"))
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("PSYCHE_HOME", root.join("home"))
        .env("PSYCHE_ENGINES", "none")
        .env("PSYCHE_FORMAT", "openai-responses")
        .env("ICARUS_BASE_URL", gateway.base_url())
        .env("ICARUS_API_KEY", "fixture-only");
    command
}

fn open(root: &Path, gateway: &Gateway, args: &[&str]) -> Rpc {
    let mut command = command(root, gateway);
    let base = ["rpc", "--session", "work", "--model", "fixture"];
    let rpc = Rpc::spawn(command.args(base).args(args));
    rpc.until("ready");
    rpc
}

fn journal(root: &Path) -> Vec<Item> {
    let key = SessionKey {
        owner: Owner::new("psyche", "local", "core").unwrap(),
        name: "work".into(),
    };
    let sessions = psys_session_journal::Sessions::at(root.join("home/sessions"));
    sessions.entries(&key).unwrap().items
}

fn holds(root: &Path) -> usize {
    let items = journal(root);
    let held = |item: &&Item| matches!(&item.event, Entry::Note(name, _) if name == "work-hold");
    items.iter().filter(held).count()
}

/// Play the replies as one message each and return the answer that stood, the
/// number of holds and the requests. Every reply has to be used.
fn play(turns: &[&[String]]) -> (String, usize, Vec<Value>) {
    let root = scene();
    let replies = turns.concat();
    let expected = replies.len();
    let gateway = Gateway::new(replies);
    let mut rpc = open(root.path(), &gateway, &[]);
    let mut answer = String::new();
    for id in 1..=turns.len() {
        rpc.send(json!({"type":"prompt","id":id,"text":"Port both tables."}));
        rpc.until("accepted");
        answer = rpc.until("done")["answer"].as_str().unwrap().to_owned();
    }
    rpc.finish(0);
    let requests = gateway.requests();
    assert_eq!(requests.len(), expected);
    (answer, holds(root.path()), requests)
}

#[test]
fn open_items_hold_an_early_answer_until_they_are_done() {
    let turn = [list(false), text("One."), list(true), text("Both.")];
    let (answer, held, requests) = play(&[&turn]);
    assert_eq!((answer.as_str(), held), ("Both.", 1));
    let last = |request: &Value| {
        let input = request["input"].as_array().unwrap();
        input[input.len() - 2..]
            .iter()
            .map(Value::to_string)
            .collect::<String>()
    };
    assert!(!requests[1].to_string().contains(HELD));
    let reminder = last(&requests[2]);
    assert!(reminder.contains(HELD) && reminder.contains(&format!("Still open: {OPEN}")));
    assert!(!reminder.contains("Port the first table"));

    // Items the person dropped are left out, which settles them as well.
    let dropped = call("work_list", json!({"items":[]}));
    let (_, held, _) = play(&[&[list(false), dropped, text("Dropped.")]]);
    assert_eq!(held, 0);
}

#[test]
fn an_answer_is_held_at_most_twice() {
    let turn = [
        list(false),
        text("One."),
        read(),
        text("Two."),
        read(),
        text("Three."),
    ];
    let (answer, held, _) = play(&[&turn]);
    assert_eq!((answer.as_str(), held), ("Three.", 2));
    // Without any work after a reminder, the next answer stands.
    let (answer, held, _) = play(&[&[list(false), text("One."), text("Two.")]]);
    assert_eq!((answer.as_str(), held), ("Two.", 1));
}

#[test]
fn ordinary_turns_are_never_held() {
    let (_, held, requests) = play(&[
        &[text("Hello.")],
        &[read(), text("It says: tide.")],
        // Words about open work are no list.
        &[text("TODO: the second table is not finished yet.")],
    ]);
    assert_eq!(held, 0);
    assert!(!requests.iter().any(|r| r.to_string().contains(HELD)));
    let offered = requests[0]["tools"].as_array().unwrap();
    assert!(offered.iter().any(|tool| tool["name"] == "work_list"));
    // An invalid list changes nothing.
    let wrong = call("work_list", json!({"items":[{"text":""}]}));
    let (_, held, _) = play(&[&[wrong, text("There is nothing to list.")]]);
    assert_eq!(held, 0);
}

#[test]
fn a_question_and_the_next_message_come_before_the_list() {
    let asked = [
        list(false),
        text("The two tables differ. Which one is right?"),
    ];
    let (answer, held, _) = play(&[&asked, &[text("Hello.")], &[read(), text("Tide.")]]);
    assert_eq!((answer.as_str(), held), ("Tide.", 0));
}

#[test]
fn a_refusal_a_stop_and_plan_mode_let_the_run_end() {
    let shell = || call("shell", json!({"command":"sleep 30"}));
    // The person says no to a command.
    let root = scene();
    let gateway = Gateway::new(vec![list(false), shell(), text("I left it alone.")]);
    let mut every = command(root.path(), &gateway);
    every.env("PSYCHE_APPROVALS", "every");
    let mut rpc = Rpc::spawn(every.args(["rpc", "--session", "work", "--model", "fixture"]));
    rpc.until("ready");
    rpc.prompt("Port both tables.");
    let asked = rpc.until("permission");
    assert_eq!(asked["tool"], "shell");
    rpc.send(
        json!({"type":"decision","id":2,"run":asked["run"],"act":asked["act"],
        "revision":asked["revision"],"permission":asked["permission"],"allow":false}),
    );
    rpc.until("decision");
    assert_eq!(rpc.until("done")["answer"], "I left it alone.");
    rpc.finish(0);
    assert_eq!(holds(root.path()), 0);

    // The person stops a command that runs.
    let root = scene();
    let gateway = Gateway::new(vec![list(false), shell(), text("Hello.")]);
    let mut rpc = open(root.path(), &gateway, &[]);
    let run = rpc.prompt("Port both tables.");
    while rpc.until("tool_started")["tool"] != "shell" {}
    rpc.send(json!({"type":"stop","id":3,"run":run}));
    rpc.until("stopped");
    assert_eq!(gateway.requests().len(), 2);
    rpc.send(json!({"type":"prompt","id":4,"text":"Hello."}));
    rpc.until("accepted");
    assert_eq!(rpc.until("done")["answer"], "Hello.");
    rpc.finish(0);
    assert_eq!(holds(root.path()), 0);

    // A plan lists work that plan mode cannot do.
    let root = scene();
    let gateway = Gateway::new(vec![list(false), text("This is the plan.")]);
    let mut rpc = open(root.path(), &gateway, &["--mode", "plan"]);
    rpc.until("mode");
    rpc.prompt("Plan both tables.");
    assert_eq!(rpc.until("done")["answer"], "This is the plan.");
    rpc.finish(0);
    assert_eq!(holds(root.path()), 0);
}

#[test]
fn open_items_stand_once_beside_every_summary_until_they_are_done() {
    let root = scene();
    let gateway = Gateway::new(vec![
        list(false),
        text("Which table is right?"),
        text("handoff A"),
        text("Noted."),
        text("handoff B"),
        text("Noted again."),
        list(true),
        text("Both."),
        text("handoff C"),
        text("Bye."),
    ]);
    // Each command is a new process, so the list also survives a restart.
    let run = |words: &str| {
        let output = command(root.path(), &gateway)
            .env("PSYCHE_CONTEXT_WINDOW", "25400")
            .args(["run", "--session", "work", "--model", "fixture", words])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    };
    let long = "old inventory ".repeat(1_500);
    run(&long);
    run(&long);
    run(&long);
    run("Finish it.");
    run(&long);
    let kept: Vec<Vec<_>> = journal(root.path())
        .into_iter()
        .filter_map(|item| match item.event {
            Entry::Shortened(cut) => Some(cut.notes),
            _ => None,
        })
        .map(|notes| notes.into_iter().map(|note| note.text).collect())
        .collect();
    let open = format!("Unfinished: {OPEN}\nEvidence: Its test fails.");
    assert_eq!(kept, [vec![open.clone()], vec![open], vec![]]);
    let sent = gateway.requests();
    assert_eq!(sent.len(), 10);
    for at in [3, 5] {
        assert_eq!(sent[at].to_string().matches(OPEN).count(), 1, "{at}");
    }
    assert!(!sent[9].to_string().contains(OPEN));
    // The later messages said nothing about the list, so none was held.
    assert_eq!(holds(root.path()), 0);
}

#[test]
fn a_reopened_screen_shows_the_list_that_the_model_still_has() {
    let root = scene();
    let mut replies = [
        list(false),
        text("Which table is right?"),
        text("Noted."),
        list(true),
        text("Both."),
    ]
    .into_iter();
    // A summary can also be prepared beside any of these requests.
    const HANDOFF: &str = "Write only a concise handoff";
    let gateway = Gateway::routed(usize::MAX, move |bytes| {
        if String::from_utf8_lossy(bytes).contains(HANDOFF) {
            return Some(text("handoff"));
        }
        replies.next()
    });
    // Every process is a restart, and the small window forces a summary.
    let open = || {
        let mut command = command(root.path(), &gateway);
        command.env("PSYCHE_CONTEXT_WINDOW", "25400");
        let rpc = Rpc::spawn(command.args(["rpc", "--session", "work", "--model", "fixture"]));
        rpc.until("ready");
        rpc
    };
    let long = "old inventory ".repeat(1_500);
    let mut rpc = open();
    rpc.send(json!({"type":"prompt","id":1,"text":long}));
    rpc.until("accepted");
    let live = rpc.until("tool_started")["list"].clone();
    rpc.until("done");
    rpc.finish(0);
    let mut rpc = open();
    rpc.send(json!({"type":"prompt","id":1,"text":long}));
    rpc.until("accepted");
    rpc.until("shortened");
    rpc.until("done");
    rpc.finish(0);

    // What the model reads beside its summary.
    let kept: Vec<_> = journal(root.path())
        .into_iter()
        .filter_map(|item| match item.event {
            Entry::Shortened(cut) => Some(cut.notes),
            _ => None,
        })
        .flatten()
        .map(|note| note.text)
        .collect();
    let mut rpc = open();
    rpc.send(json!({"type":"history","id":1}));
    let shown = rpc.until("history")["list"].clone();
    rpc.send(json!({"type":"replay","id":2,"after":0}));
    let replayed = rpc.until("tool_started")["list"].clone();
    for event in ["done", "shortened", "done", "replayed"] {
        rpc.until(event);
    }
    assert_eq!((&shown, &replayed), (&live, &live));
    let parts = shown.as_array().unwrap();
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[0]["evidence"], "Its test passes.");
    let open_parts: Vec<_> = parts
        .iter()
        .filter(|part| part["done"] == false)
        .map(|part| {
            let field = |name: &str| part[name].as_str().unwrap();
            format!(
                "Unfinished: {}\nEvidence: {}",
                field("text"),
                field("evidence")
            )
        })
        .collect();
    assert_eq!(kept, open_parts);
    let requests = gateway.requests().into_iter();
    let mut requests = requests.map(|request| request["input"].to_string());
    let request = requests.rfind(|input| !input.contains(HANDOFF)).unwrap();
    for text in &open_parts {
        let quoted = Value::from(text.as_str()).to_string();
        assert!(request.contains(quoted.trim_matches('"')), "{request}");
    }

    // Finishing the work changes both.
    rpc.send(json!({"type":"prompt","id":3,"text":"Finish it."}));
    rpc.until("accepted");
    rpc.until("done");
    rpc.send(json!({"type":"history","id":4}));
    let shown = rpc.until("history")["list"].clone();
    assert!(
        shown
            .as_array()
            .unwrap()
            .iter()
            .all(|part| part["done"] == true)
    );
    rpc.finish(0);
}
