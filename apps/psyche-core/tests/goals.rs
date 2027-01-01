// SPDX-License-Identifier: AGPL-3.0-only
//! Work envelopes and goals in the installed program: what a door lets through,
//! what a child is told, and how a goal is proved over several conversations.
#[path = "stop_work/rpc.rs"]
#[expect(dead_code)]
mod rpc;
mod support;

use psys_types::Format;
use rpc::{Rpc, reply};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::{fs, time::Duration, time::Instant};
use support::Gateway;

const FIRST: &str = "berths/assign-by-draft";
const SECOND: &str = "berths/waiting-list";

/// A session takes each request ID once.
static IDS: AtomicU64 = AtomicU64::new(1_000);

struct Scene {
    home: tempfile::TempDir,
    work: PathBuf,
}

impl Scene {
    /// A committed repository of the harbor product, with its design map.
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let work = home.path().canonicalize().unwrap().join("work");
        for folder in [
            ".design-map/evidence",
            "crates/berths",
            "crates/tides",
            "apps/desk",
            "docs",
        ] {
            fs::create_dir_all(work.join(folder)).unwrap();
        }
        let from =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/harness/tests/design_map");
        for name in ["map.json", "decisions.json", "evidence/tide-tables.json"] {
            fs::copy(from.join(name), work.join(".design-map").join(name)).unwrap();
        }
        fs::copy(from.join("workspace.txt"), work.join("Cargo.toml")).unwrap();
        for name in ["berths", "tides"] {
            fs::write(work.join("crates").join(name).join("Cargo.toml"), "").unwrap();
        }
        fs::write(work.join("crane.txt"), "slow gears\n").unwrap();
        let scene = Self { home, work };
        scene.git(&["init", "-q", "-b", "main", "."]);
        scene.git(&["config", "user.name", "a"]);
        scene.git(&["config", "user.email", "b"]);
        scene.git(&["add", "."]);
        scene.git(&["commit", "-qm", "first"]);
        scene
    }

    fn git(&self, args: &[&str]) {
        let mut git = Command::new("git");
        let output = git.current_dir(&self.work).args(args).output().unwrap();
        assert!(output.status.success(), "{output:?}");
    }

    /// The default agent, or the one whose calls all wait for an answer.
    fn open(&self, gateway: &Gateway, session: &str, asks: bool) -> Rpc {
        let mut command = support::binary();
        if !asks {
            command.env_remove("PSYCHE_PRESET");
        }
        command
            .current_dir(&self.work)
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", self.home.path())
            .env("PSYCHE_FORMAT", "openai-responses")
            .env("PSYCHE_MODEL", "fixture")
            .env("PSYCHE_ENGINES", "none")
            .env("ICARUS_BASE_URL", gateway.base_url())
            .env("ICARUS_API_KEY", "fixture-only")
            .args(["rpc", "--session", session]);
        let rpc = Rpc::spawn(&mut command);
        rpc.until("ready");
        rpc
    }

    /// What is left of the copies of every session.
    fn copies(&self) -> usize {
        let mut found = 0;
        let mut folders = vec![self.home.path().to_path_buf()];
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
                if entry.file_name() == "copies" {
                    found += fs::read_dir(entry.path()).unwrap().count();
                } else if entry.file_type().unwrap().is_dir() && entry.path() != self.work {
                    folders.push(entry.path());
                }
            }
        }
        found
    }
}

fn call(id: &str, tool: &str, args: Value) -> String {
    reply(Format::Responses, Some((id, tool, args)))
}

fn shell(id: &str, command: &str) -> String {
    call(id, "shell", json!({"command": command}))
}

fn child(id: &str, name: &str, mode: &str) -> String {
    let args = json!({"name":name,"task":"Count the teeth of the gears.","mode":mode});
    call(id, "delegate", args)
}

fn answer() -> String {
    reply(Format::Responses, None)
}

fn door(rpc: &mut Rpc, name: &str) {
    rpc.send(json!({"type":"use_skill","id":IDS.fetch_add(1, Relaxed),"skill":name}));
    let deadline = Instant::now() + Duration::from_secs(15);
    while rpc.next_event(deadline)["type"] != "skill_added" {}
}

/// Send words, allow every question and return how many there were and the
/// outcome of each call.
fn turn(rpc: &mut Rpc, text: &str) -> (usize, Vec<(String, String)>) {
    rpc.send(json!({"type":"prompt","id":IDS.fetch_add(1, Relaxed),"text":text}));
    let deadline = Instant::now() + Duration::from_secs(60);
    let (mut asked, mut ended) = (0, Vec::new());
    loop {
        let event = rpc.next_event(deadline);
        match event["type"].as_str().unwrap() {
            "permission" => {
                asked += 1;
                rpc.send(
                    json!({"type":"decision","id":IDS.fetch_add(1, Relaxed),"run":event["run"],
                    "act":event["act"],"revision":event["revision"],
                    "permission":event["permission"],"allow":true}),
                );
            }
            "tool_ended" => ended.push((
                event["call"].as_str().unwrap().to_owned(),
                event["outcome"].as_str().unwrap().to_owned(),
            )),
            "done" => return (asked, ended),
            "error" | "failed" => panic!("{event}"),
            _ => {}
        }
    }
}

fn outcomes(ended: &[(String, String)]) -> Vec<(&str, &str)> {
    (ended.iter())
        .map(|(call, outcome)| (call.as_str(), outcome.as_str()))
        .collect()
}

fn goal(rpc: &mut Rpc, action: Value) -> (bool, String) {
    rpc.send(json!({"type":"goal","id":IDS.fetch_add(1, Relaxed),"action":action}));
    let reply = rpc.until("goal");
    let text = reply["text"].as_str().unwrap().to_owned();
    (reply["ok"].as_bool().unwrap(), text)
}

/// What the model was given for call `id`.
fn result(request: &Value, id: &str) -> String {
    let items = request["input"].as_array().unwrap();
    let of = |item: &&Value| item["type"] == "function_call_output" && item["call_id"] == id;
    items.iter().find(of).expect(id)["output"].to_string()
}

#[test]
fn a_door_that_only_looks_reads_and_gives_a_child_no_more_than_that() {
    let scene = Scene::new();
    let args = json!({"path":"note.txt","content":"changed"});
    let gateway = Gateway::new(vec![
        call("write", "write", args),
        call("read", "read", json!({"path":"crane.txt"})),
        call("grep", "grep", json!({"pattern":"gears"})),
        child("wide", "gears", "edit"),
        child("fits", "gears", "read_only"),
        answer(),
        answer(),
        child("again", "gears", "read_only"),
        answer(),
        answer(),
    ]);
    let mut rpc = scene.open(&gateway, "job", false);
    door(&mut rpc, "dw");
    let (asked, ended) = turn(&mut rpc, "Why is the crane slow?");
    assert_eq!(asked, 0);
    assert_eq!(
        outcomes(&ended)[..4],
        [
            ("write", "blocked"),
            ("read", "done"),
            ("grep", "done"),
            ("wide", "blocked"),
        ]
    );
    rpc.finish(0);
    // The same envelope is there after a restart.
    let mut rpc = scene.open(&gateway, "job", false);
    turn(&mut rpc, "Once more.");
    rpc.finish(0);
    assert!(!scene.work.join("note.txt").exists());

    let requests = gateway.requests();
    assert_eq!(requests.len(), 10);
    assert!(result(&requests[2], "read").contains("slow gears"));
    assert!(result(&requests[3], "grep").contains("crane.txt"));
    // No child started for the wider request, and the model knows why.
    let refused = result(&requests[4], "wide");
    assert!(
        refused.contains("Act reaches further than Look"),
        "{refused}"
    );
    let told = |n: usize| requests[n]["input"].to_string();
    for part in [
        "Count the teeth of the gears.",
        "Why is the crane slow?",
        "Read and search only. Change nothing.",
        "the answer would need a change to files or settings",
    ] {
        assert!(told(5).contains(part), "{part}: {}", told(5));
        assert!(told(8).contains(part), "{part}: {}", told(8));
    }
    assert!(!told(5).contains("Larnax skill"));
}

#[test]
fn the_door_that_acts_adds_no_question_to_ordinary_coding() {
    let coding = || {
        vec![
            call(
                "new",
                "write",
                json!({"path":"src/teeth.py","content":"print(6 * 7)\n"}),
            ),
            call(
                "edit",
                "edit",
                json!({"path":"crane.txt","edits":[{"oldText":"slow","newText":"fast"}]}),
            ),
            shell("test", "test -s src/teeth.py && echo ok > out.log"),
            shell("drop", "rm -rf out.log"),
            shell("save", "git add -A && git commit -qm second"),
            child("split", "gears", "edit"),
            shell("child", "echo 42 > teeth.txt"),
            answer(),
            answer(),
        ]
    };
    for asks in [false, true] {
        let mut seen = Vec::new();
        for through in [None, Some("dg")] {
            let scene = Scene::new();
            let gateway = Gateway::new(coding());
            let mut rpc = scene.open(&gateway, "job", asks);
            if let Some(name) = through {
                door(&mut rpc, name);
            }
            let (asked, ended) = turn(&mut rpc, "Make the crane fast.");
            rpc.finish(0);
            // Where every call waits for an answer, the sandbox also keeps
            // Git's folder closed and a child cannot ask.
            let failed = ended.iter().filter(|(_, how)| how != "done");
            assert_eq!(failed.count(), usize::from(asks), "{ended:?}");
            assert_eq!(scene.work.join("teeth.txt").exists(), !asks);
            assert_eq!(scene.copies(), 0);
            seen.push((asked, ended));
        }
        assert_eq!(seen[0], seen[1]);
        assert_eq!(seen[1].0 == 0, !asks);
    }
}

#[test]
fn a_door_that_checks_tries_things_out_in_a_copy_that_goes_away() {
    let scene = Scene::new();
    fs::write(scene.work.join("crane.txt"), "slower gears\n").unwrap();
    let gateway = Gateway::new(vec![
        shell("here", "echo changed > crane.txt"),
        child("try", "gears", "edit"),
        // The copy holds what is not committed yet.
        shell(
            "there",
            "cat crane.txt; echo fast > crane.txt; git add -A; git commit -qm x; cat crane.txt",
        ),
        answer(),
        answer(),
    ]);
    let mut rpc = scene.open(&gateway, "job", false);
    door(&mut rpc, "dc");
    let (asked, ended) = turn(&mut rpc, "Does the crane turn?");
    assert_eq!(asked, 0);
    assert_eq!(outcomes(&ended)[0], ("here", "blocked"));
    rpc.finish(0);
    let requests = gateway.requests();
    let tried = result(&requests[3], "there");
    assert!(
        tried.contains("slower gears") && tried.contains("fast"),
        "{tried}"
    );
    assert!(requests[2]["input"].to_string().contains("disposable copy"));
    let original = fs::read_to_string(scene.work.join("crane.txt")).unwrap();
    assert_eq!(original, "slower gears\n");
    let log = Command::new("git")
        .current_dir(&scene.work)
        .args(["log", "--oneline", "--all"])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8(log.stdout).unwrap().lines().count(), 1);
    assert_eq!(scene.copies(), 0);
}

#[test]
fn a_goal_goes_on_in_another_conversation_until_the_person_accepts_it() {
    let scene = Scene::new();
    let gateway = Gateway::new(vec![
        shell("fails", "test -e assigned"),
        answer(),
        shell("passes", "test -e crane.txt"),
        answer(),
        answer(),
        shell("second", "test -d docs"),
        answer(),
        answer(),
    ]);
    let mut rpc = scene.open(&gateway, "one", false);
    // A missing card is named before anything starts.
    let open = json!({"open":{"name":"quay","cards":[FIRST,"berths/none"]}});
    let (ok, text) = goal(&mut rpc, open);
    assert!(!ok && text.contains("berths/none"), "{text}");
    assert!(
        goal(&mut rpc, json!("status"))
            .1
            .contains("No goal is open")
    );

    let open = json!({"open":{"name":"quay","cards":[FIRST,SECOND]}});
    let (ok, text) = goal(&mut rpc, open);
    assert!(
        ok && text.contains(&format!("{FIRST}: shallow on the map, 0 of 2")),
        "{text}"
    );
    let step = |verb: &str, step: &str| json!({verb:{"goal":"quay","step":step}});
    assert!(goal(&mut rpc, step("begin", FIRST)).0);
    let done = |step: &str, more: Value| {
        let mut done = json!({"goal":"quay","step":step});
        let more = more.as_object().unwrap().clone();
        done.as_object_mut().unwrap().extend(more);
        json!({"done":done})
    };
    // Neither a file nor someone's word stands in for a test.
    for other in [json!({"files":["crane.txt"]}), json!({"seen":true})] {
        let (ok, text) = goal(&mut rpc, done(FIRST, other));
        assert!(!ok && text.contains("refuses a shallow berth"), "{text}");
    }
    // Nor does a run that nobody saw.
    let (ok, text) = goal(&mut rpc, done(FIRST, json!({"run":"test -e crane.txt"})));
    assert!(!ok && text.contains("No run of"), "{text}");

    turn(&mut rpc, "Try it.");
    let (ok, text) = goal(&mut rpc, done(FIRST, json!({"run":"test -e assigned"})));
    assert!(ok && text.contains(&format!("{FIRST}: failed")), "{text}");
    assert!(goal(&mut rpc, step("again", FIRST)).0);
    assert!(goal(&mut rpc, step("begin", FIRST)).0);
    turn(&mut rpc, "Fix it.");
    let (ok, text) = goal(&mut rpc, done(FIRST, json!({"run":"test -e crane.txt"})));
    assert!(ok && text.contains("2 of 2 lines proved"), "{text}");
    let (ok, text) = goal(&mut rpc, json!({"accept":{"goal":"quay"}}));
    assert!(!ok && text.contains(SECOND), "{text}");
    let before = goal(&mut rpc, json!("status")).1;
    rpc.finish(0);

    // Another conversation sees the same progress, and so does its model.
    let mut rpc = scene.open(&gateway, "two", false);
    assert_eq!(goal(&mut rpc, json!("status")).1, before);
    turn(&mut rpc, "Good morning.");
    // The map alone says what state a card is in, and both show it.
    let path = scene.work.join(".design-map/map.json");
    let text = fs::read_to_string(&path).unwrap();
    fs::write(&path, text.replacen("\"shallow\"", "\"in_progress\"", 1)).unwrap();
    rpc.send(json!({"type":"map","id":IDS.fetch_add(1, Relaxed),"action":"status"}));
    let map = rpc.until("map")["text"].as_str().unwrap().to_owned();
    let text = goal(&mut rpc, json!("status")).1;
    assert!(
        text.contains(&format!("{FIRST}: in_progress on the map, 2 of 2")),
        "{text}\n{map}"
    );
    assert!(map.contains("in_progress") || map.contains(FIRST), "{map}");

    assert!(goal(&mut rpc, step("begin", SECOND)).0);
    turn(&mut rpc, "Go on.");
    let (ok, text) = goal(&mut rpc, done(SECOND, json!({"run":"test -d docs"})));
    assert!(ok && text.contains("until you accept it"), "{text}");
    rpc.finish(0);

    // All evidence is there, and the goal is still open.
    let mut rpc = scene.open(&gateway, "three", false);
    assert!(
        goal(&mut rpc, json!("status"))
            .1
            .contains("until you accept it")
    );
    assert!(goal(&mut rpc, json!({"accept":{"goal":"quay"}})).0);
    let text = goal(&mut rpc, json!("status")).1;
    assert!(text.contains("Accepted: quay"), "{text}");
    assert!(!goal(&mut rpc, step("again", FIRST)).0);
    turn(&mut rpc, "Thanks.");
    rpc.finish(0);

    let requests = gateway.requests();
    let told = requests[4]["input"].to_string();
    assert!(
        told.contains("Goal quay") && told.contains("2 of 2 lines proved"),
        "{told}"
    );
}

#[test]
fn a_child_named_after_a_running_step_gets_that_step_alone() {
    let scene = Scene::new();
    let red = format!("{FIRST}/red");
    let gateway = Gateway::new(vec![child("split", &red, "edit"), answer(), answer()]);
    let mut rpc = scene.open(&gateway, "job", false);
    let open = json!({"open":{"name":"quay","cards":[FIRST],"method":"tdd"}});
    let (ok, text) = goal(&mut rpc, open);
    assert!(ok && text.contains(&format!("{red}: ready")), "{text}");
    let green = json!({"begin":{"goal":"quay","step":format!("{FIRST}/green")}});
    assert!(!goal(&mut rpc, green).0);
    assert!(goal(&mut rpc, json!({"begin":{"goal":"quay","step":red}})).0);
    turn(&mut rpc, "Split it.");
    rpc.finish(0);
    let told = gateway.requests()[1]["input"].to_string();
    for part in ["smallest test that shows", "Count the teeth", "two fixes"] {
        assert!(told.contains(part), "{part}: {told}");
    }
    assert!(!told.contains("smallest change to the product"), "{told}");
}
