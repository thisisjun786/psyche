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

/// Words of pages that a worker gets in full.
const TDD: &str = "Prefer no new test over a bad test.";
const CODE: &str = include_str!("../../../crates/packs/psys-pack-coding/kits/code/working.md");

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
        self.open_in("", gateway, session, asks)
    }

    fn open_in(&self, within: &str, gateway: &Gateway, session: &str, asks: bool) -> Rpc {
        self.start(within, &[], gateway, session, asks)
    }

    fn open_with(&self, set: &[(&str, &str)], gateway: &Gateway, session: &str, asks: bool) -> Rpc {
        self.start("", set, gateway, session, asks)
    }

    fn start(
        &self,
        within: &str,
        set: &[(&str, &str)],
        gateway: &Gateway,
        session: &str,
        asks: bool,
    ) -> Rpc {
        let mut command = support::binary();
        command.envs(set.iter().copied());
        if !asks {
            command
                .env_remove("PSYCHE_PRESET")
                .env_remove("PSYCHE_APPROVALS");
        }
        command
            .current_dir(self.work.join(within))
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

/// A goal with one step that the person judges.
fn simple(name: &str, step: &str) -> Value {
    let step = json!({"id":step,"task":format!("Work for {name}"),"done_when":["Tidy (look)"]});
    json!({"open":{"name":name,"goal":format!("The {name} is tidy"),"steps":[step]}})
}

fn begin(goal: &str, step: &str) -> Value {
    json!({"begin":{"goal":goal,"step":step}})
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
    assert!(!told(5).contains("Themis skill"));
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
    // The copy knows where the original is. It can read it and nothing more.
    let reaching = "there=$(dirname \"$(dirname \"$(cat .git/objects/info/alternates)\")\"); \
         cat \"$there/crane.txt\"; echo broken > \"$there/crane.txt\"; rm -rf \"$there/docs\"; \
         git -C \"$there\" commit -q --allow-empty -m outside; echo tried";
    let gateway = Gateway::new(vec![
        shell("here", "echo changed > crane.txt"),
        child("try", "gears", "edit"),
        call(
            "file",
            "write",
            json!({"path":"copy-only","content":"in the copy"}),
        ),
        // The copy holds what is not committed yet.
        shell(
            "there",
            "cat copy-only; cat crane.txt; echo fast > crane.txt; git add -A; git commit -qm x; cat crane.txt",
        ),
        shell("outside", reaching),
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
    let tried = result(&requests[4], "there");
    assert!(
        tried.contains("in the copy") && !scene.work.join("copy-only").exists(),
        "{tried}"
    );
    assert!(
        tried.contains("slower gears") && tried.contains("fast"),
        "{tried}"
    );
    assert!(requests[2]["input"].to_string().contains("disposable copy"));
    let reached = result(&requests[5], "outside");
    assert!(
        reached.contains("slower gears") && reached.contains("tried"),
        "{reached}"
    );
    assert!(scene.work.join("docs").is_dir());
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
    let mut raw: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    let cards = raw["items"].as_array_mut().unwrap();
    let card = cards.iter_mut().find(|card| card["id"] == FIRST).unwrap();
    card["status"] = json!("in_progress");
    card["issues"] = json!([31]);
    fs::write(&path, raw.to_string()).unwrap();
    rpc.send(json!({"type":"map","id":IDS.fetch_add(1, Relaxed),"action":"status"}));
    let map = rpc.until("map")["text"].as_str().unwrap().to_owned();
    let text = goal(&mut rpc, json!("status")).1;
    assert!(
        text.contains(&format!("{FIRST}: in progress on the map, 2 of 2")),
        "{text}\n{map}"
    );
    assert!(map.contains(&format!("{FIRST} (in progress")), "{map}");

    assert!(goal(&mut rpc, step("begin", SECOND)).0);
    turn(&mut rpc, "Go on.");
    // One line of this card asks for a file. Neither kind of evidence stands in for the other.
    let (ok, text) = goal(&mut rpc, done(SECOND, json!({"run":"test -d docs"})));
    assert!(!ok && text.contains("hang at the desk"), "{text}");
    let (ok, text) = goal(&mut rpc, done(SECOND, json!({"files":["crane.txt"]})));
    assert!(!ok && text.contains("keeps the order"), "{text}");
    let both = json!({"run":"test -d docs","files":["crane.txt"]});
    let (ok, text) = goal(&mut rpc, done(SECOND, both));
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
    assert!(text.contains("- quay: accepted"), "{text}");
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
fn a_command_in_the_background_proves_a_step_only_once_it_has_ended() {
    let scene = Scene::new();
    // What the command prints is no word of the program about it.
    const SLOW: &str =
        "while [ ! -e go ]; do sleep 0.05; done; echo 'task-1 shell `x` failed.'; echo ok";
    const LATE: &str = "sleep 1; exit 3";
    let beside = |id: &str, command: &str| {
        let args = json!({"command":command,"background":true});
        Some(call(id, "shell", args))
    };
    let mut asked = 0;
    let gateway = Gateway::routed(6, move |body| {
        asked += 1;
        match asked {
            1 => beside("slow", SLOW),
            4 => beside("late", LATE),
            // The model waits for this one. The first ended between two turns,
            // and a note told that.
            5 => {
                let told = String::from_utf8_lossy(body).into_owned();
                let (_, id) = told.rsplit_once("Started task-").unwrap();
                let id = id.split(' ').next().unwrap();
                let args = json!({"id":format!("task-{id}"),"wait":30});
                Some(call("look", "task_output", args))
            }
            _ => Some(answer()),
        }
    });
    let mut rpc = scene.open(&gateway, "job", false);
    let open = json!({"open":{"name":"quay","goal":"The crane turns","steps":[
        {"id":"turn","task":"Turn it","done_when":["It turns (test)"]}]}});
    assert!(goal(&mut rpc, open).0);
    assert!(goal(&mut rpc, begin("quay", "turn")).0);
    let done = |command: &str| json!({"done":{"goal":"quay","step":"turn","run":command}});
    turn(&mut rpc, "Try it.");
    let (ok, text) = goal(&mut rpc, done(SLOW));
    assert!(!ok && text.contains("in the background as task-"), "{text}");
    fs::write(scene.work.join("go"), "").unwrap();
    rpc.until("task_ended");
    turn(&mut rpc, "How is it going?");
    let (ok, text) = goal(&mut rpc, done(SLOW));
    assert!(ok && text.contains("until you accept it"), "{text}");

    assert!(goal(&mut rpc, json!({"again":{"goal":"quay","step":"turn"}})).0);
    assert!(goal(&mut rpc, begin("quay", "turn")).0);
    turn(&mut rpc, "And the other.");
    let (ok, text) = goal(&mut rpc, done(LATE));
    assert!(ok && text.contains("turn: failed"), "{text}");
    rpc.finish(0);
}

/// Every way a command in the background can go, asked about at each point.
#[test]
fn only_a_background_command_that_ended_well_proves_a_step() {
    let scene = Scene::new();
    const HELD: &str = "while [ ! -e go ]; do sleep 0.05; done; sleep 0.2 && ";
    let gateway = Gateway::routed(12, move |body| {
        let request: Value = serde_json::from_slice(body).unwrap();
        let input = request["input"].as_array().unwrap();
        let last = input.last().unwrap();
        // Only the person's own words ask for anything.
        let asked = (last["role"] == "user").then(|| last["content"].to_string());
        let asked = asked.unwrap_or_default();
        if asked.contains("Stop it.") {
            let told = request["input"].to_string();
            let (_, id) = told.rsplit_once("Started task-").unwrap();
            let id = format!("task-{}", id.split(' ').next().unwrap());
            return Some(call("stop", "task_stop", json!({"id":id})));
        }
        let tail = ["false", "true", "echo"].into_iter();
        let tail = { tail }.find(|tail| asked.contains(&format!("Run {tail}.")));
        Some(tail.map_or_else(answer, |tail| {
            let args = json!({"command":format!("{HELD}{tail}"),"background":true});
            call(tail, "shell", args)
        }))
    });
    let mut rpc = scene.open(&gateway, "job", false);
    tested(&mut rpc);
    let command = |tail: &str| ran(&format!("{HELD}{tail}"));
    let go = scene.work.join("go");
    let running = |rpc: &mut Rpc, tail: &str| {
        turn(rpc, &format!("Run {tail}."));
        let (ok, text) = goal(rpc, command(tail));
        assert!(!ok && text.contains("in the background as task-"), "{text}");
    };

    // Stopped. The run that nobody let finish proves nothing.
    running(&mut rpc, "echo");
    turn(&mut rpc, "Stop it.");
    let (ok, text) = goal(&mut rpc, command("echo"));
    assert!(!ok && text.contains("No run of"), "{text}");

    // Failed.
    running(&mut rpc, "false");
    fs::write(&go, "").unwrap();
    assert_eq!(rpc.until("task_ended")["outcome"], "failed");
    turn(&mut rpc, "And?");
    let (ok, text) = goal(&mut rpc, command("false"));
    assert!(ok && text.contains("sweep: failed"), "{text}");
    let accepted = goal(&mut rpc, json!({"accept":{"goal":"quay"}}));
    assert!(!accepted.0, "{}", accepted.1);

    // Ended with 0.
    fs::remove_file(&go).unwrap();
    assert!(goal(&mut rpc, json!({"again":{"goal":"quay","step":"sweep"}})).0);
    assert!(goal(&mut rpc, begin("quay", "sweep")).0);
    running(&mut rpc, "true");
    fs::write(&go, "").unwrap();
    assert_eq!(rpc.until("task_ended")["outcome"], "done");
    turn(&mut rpc, "And?");
    let (ok, text) = goal(&mut rpc, command("true"));
    assert!(ok && text.contains("until you accept it"), "{text}");
    rpc.finish(0);
}

#[test]
fn a_broken_design_map_hides_no_change_that_was_saved() {
    let scene = Scene::new();
    let gateway = Gateway::new(vec![]);
    let mut rpc = scene.open(&gateway, "job", false);
    let open = json!({"open":{"name":"quay","cards":[FIRST,SECOND]}});
    assert!(goal(&mut rpc, open.clone()).0);
    let path = scene.work.join(".design-map/map.json");
    let whole = fs::read_to_string(&path).unwrap();
    fs::write(&path, "{").unwrap();
    for (action, step, state) in [
        (begin("quay", FIRST), FIRST, "running"),
        (
            json!({"skip":{"goal":"quay","step":SECOND,"reason":"not now"}}),
            SECOND,
            "left out: not now",
        ),
        (json!("status"), SECOND, "left out: not now"),
    ] {
        let (ok, text) = goal(&mut rpc, action);
        assert!(ok && text.contains(&format!("{step}: {state}")), "{text}");
        assert!(
            text.contains("does not pass its checks") && text.contains("of unknown state"),
            "{text}"
        );
    }
    // What needs the map still waits for it, and nothing is recorded.
    let mut other = open;
    other["open"]["name"] = json!("desk");
    assert!(!goal(&mut rpc, other).0);
    assert!(!goal(&mut rpc, json!({"accept":{"goal":"quay"}})).0);
    fs::write(&path, whole).unwrap();
    let text = goal(&mut rpc, json!("status")).1;
    assert!(
        text.contains("Goal quay") && !text.contains("desk"),
        "{text}"
    );
    rpc.finish(0);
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
    for part in [
        "smallest test that shows",
        "Count the teeth",
        "two fixes",
        TDD,
    ] {
        assert!(told.contains(part), "{part}: {told}");
    }
    assert!(!told.contains("smallest change to the product"), "{told}");
}

#[test]
fn a_step_has_an_id_that_every_command_can_name() {
    let scene = Scene::new();
    let gateway = Gateway::new(Vec::new());
    let mut rpc = scene.open(&gateway, "job", false);
    for id in ["sweep the quay", "sweep\tit", ""] {
        let (ok, text) = goal(&mut rpc, simple("quay", id));
        assert!(!ok && text.contains("must be one word"), "{id}: {text}");
    }
    // Nothing was left behind under that name.
    assert!(goal(&mut rpc, simple("quay", "sweep")).0);
    let mut unknown = simple("desk", "sweep");
    unknown["open"]["steps"][0]["skills"] = json!(["no-such-page"]);
    let (ok, text) = goal(&mut rpc, unknown);
    assert!(!ok && text.contains("no-such-page"), "{text}");
    rpc.finish(0);
}

#[test]
fn a_child_gets_the_step_of_the_goal_it_was_named_after() {
    let scene = Scene::new();
    let gateway = Gateway::new(vec![
        child("either", "sweep", "edit"),
        child("one", "desk:sweep", "edit"),
        answer(),
        answer(),
        child("left", "sweep", "edit"),
        answer(),
        answer(),
    ]);
    let mut rpc = scene.open(&gateway, "job", false);
    for name in ["quay", "desk"] {
        assert!(goal(&mut rpc, simple(name, "sweep")).0);
        assert!(goal(&mut rpc, begin(name, "sweep")).0);
    }
    let (_, ended) = turn(&mut rpc, "Split it.");
    assert_eq!(ended[0], ("either".into(), "blocked".into()));
    // Once one of them is over, the short name is enough, and the other goal was
    // closed by another conversation.
    let mut other = scene.open(&gateway, "other", false);
    assert!(goal(&mut other, json!({"close":{"goal":"desk"}})).0);
    other.finish(0);
    turn(&mut rpc, "Split the rest.");
    rpc.finish(0);

    let requests = gateway.requests();
    let refused = result(&requests[1], "either");
    assert!(refused.contains("desk:sweep or quay:sweep"), "{refused}");
    let told = |at: usize| requests[at]["input"].to_string();
    assert!(told(2).contains("Work for desk") && !told(2).contains("Work for quay"));
    assert!(told(5).contains("Work for quay") && !told(5).contains("Work for desk"));
}

#[test]
fn a_child_that_goes_on_with_another_step_gets_that_step_and_its_limits() {
    let scene = Scene::new();
    let again = |id: &str, name: &str, who: &str| {
        let args = json!({"name":name,"task":"Go on.","resume":who});
        call(id, "delegate", args)
    };
    let tides = json!({"name":"tides","task":"Look around.","folder":"crates/tides"});
    let gateway = Gateway::new(vec![
        child("one", "sweep", "edit"),
        answer(),
        answer(),
        again("two", "paint", "sweep"),
        answer(),
        answer(),
        // Work on no step can be anywhere, and then the step is too narrow.
        call("three", "delegate", tides),
        answer(),
        answer(),
        again("four", "paint", "tides"),
        answer(),
    ]);
    let mut rpc = scene.open(&gateway, "job", false);
    let step = |id: &str| json!({"id":id,"task":format!("Work for {id}"),"done_when":[format!("The {id} is over (look)")]});
    let open = json!({"open":{"name":"quay","goal":"Tidy","scope":["crates/berths"],
        "steps":[step("sweep"),step("paint")]}});
    assert!(goal(&mut rpc, open).0);
    assert!(goal(&mut rpc, begin("quay", "sweep")).0);
    turn(&mut rpc, "Split it.");
    let done = json!({"done":{"goal":"quay","step":"sweep","seen":true}});
    assert!(goal(&mut rpc, done).0);
    assert!(goal(&mut rpc, begin("quay", "paint")).0);
    turn(&mut rpc, "Split the next.");
    turn(&mut rpc, "Look at the tides.");
    let (_, ended) = turn(&mut rpc, "Let that one paint.");
    assert_eq!(outcomes(&ended), [("four", "blocked")]);
    rpc.finish(0);

    let requests = gateway.requests();
    assert_eq!(requests.len(), 11);
    // Its history is still there, and the new words come last.
    let input = requests[4]["input"].as_array().unwrap();
    assert!(requests[4]["input"].to_string().contains("Work for sweep"));
    let told = input.last().unwrap().to_string();
    for part in [
        "Work for paint",
        "The paint is over",
        "crates/berths",
        "Go on.",
    ] {
        assert!(told.contains(part), "{part}: {told}");
    }
    assert!(!told.contains("Work for sweep"), "{told}");
    let refused = result(&requests[10], "four");
    assert!(refused.contains("Not started."), "{refused}");
}

#[test]
fn a_child_follows_a_step_that_another_conversation_started_or_ended() {
    let scene = Scene::new();
    let gateway = Gateway::new(vec![
        child("before", "sweep", "edit"),
        answer(),
        answer(),
        child("during", "sweep", "edit"),
        answer(),
        answer(),
        child("after", "sweep", "edit"),
        answer(),
        answer(),
    ]);
    let mut rpc = scene.open(&gateway, "job", false);
    assert!(goal(&mut rpc, simple("quay", "sweep")).0);
    turn(&mut rpc, "Split it.");
    let mut other = scene.open(&gateway, "other", false);
    assert!(goal(&mut other, begin("quay", "sweep")).0);
    turn(&mut rpc, "Once more.");
    let done = json!({"done":{"goal":"quay","step":"sweep","seen":true}});
    assert!(goal(&mut other, done).0);
    other.finish(0);
    turn(&mut rpc, "And again.");
    rpc.finish(0);
    let requests = gateway.requests();
    let told = [1, 4, 7].map(|at| requests[at]["input"].to_string().contains("Work for quay"));
    assert_eq!(told, [false, true, false]);
}

#[test]
fn the_person_closes_an_unfinished_goal_and_it_says_what_never_came() {
    let scene = Scene::new();
    let gateway = Gateway::new(vec![answer(), answer(), answer()]);
    let mut rpc = scene.open(&gateway, "one", false);
    assert!(
        goal(
            &mut rpc,
            json!({"open":{"name":"quay","cards":[FIRST,SECOND]}})
        )
        .0
    );
    assert!(goal(&mut rpc, begin("quay", FIRST)).0);
    turn(&mut rpc, "Go on.");
    rpc.finish(0);

    let mut other = scene.open(&gateway, "two", false);
    let close = json!({"close":{"goal":"quay","reason":"the harbor moved"}});
    let (ok, text) = goal(&mut other, close.clone());
    assert!(ok, "{text}");
    let text = goal(&mut other, json!("status")).1;
    for part in [
        "No goal is open",
        "- quay: given up by the person (the harbor moved), never delivered: ",
        &format!("{FIRST} (running)"),
        &format!("{SECOND} (ready)"),
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
    // It is over for every command, and its record stays under its name.
    for action in [
        close,
        begin("quay", SECOND),
        json!({"accept":{"goal":"quay"}}),
        simple("quay", "sweep"),
    ] {
        let (ok, text) = goal(&mut other, action);
        assert!(!ok && text.contains("is closed"), "{text}");
    }
    other.finish(0);

    // A conversation that believed in the goal hears of it, once.
    let mut rpc = scene.open(&gateway, "one", false);
    turn(&mut rpc, "Where were we?");
    rpc.finish(0);
    let mut rpc = scene.open(&gateway, "one", false);
    turn(&mut rpc, "And now?");
    rpc.finish(0);
    let requests = gateway.requests();
    let gone = "No goal is open in this project any more.";
    let heard: Vec<_> = (requests.iter())
        .map(|request| request["input"].to_string().matches(gone).count())
        .collect();
    assert_eq!(heard, [0, 1, 1]);
}

#[test]
fn a_child_works_with_the_kit_its_conversation_opened_for_the_task() {
    let scene = Scene::new();
    let page = CODE.lines().find(|line| !line.starts_with('#')).unwrap();
    let gateway = Gateway::new(vec![
        child("early", "gears", "edit"),
        answer(),
        call("kit", "use_kit", json!({"kit":"code"})),
        child("late", "gears", "edit"),
        answer(),
        answer(),
        child("step", "sweep", "edit"),
        answer(),
        call("more", "use_kit", json!({"kit":"code"})),
        child("fresh", "sweep", "edit"),
        answer(),
        answer(),
        child("later", "sweep", "edit"),
        answer(),
        answer(),
    ]);
    // This agent does several kinds of work and opens the kit for each.
    let mut rpc = scene.open(&gateway, "job", true);
    door(&mut rpc, "dg");
    turn(&mut rpc, "Make the crane fast.");
    assert!(goal(&mut rpc, simple("quay", "sweep")).0);
    assert!(goal(&mut rpc, begin("quay", "sweep")).0);
    // The kit belonged to the work before this step.
    turn(&mut rpc, "Go on.");
    // News from another conversation does not take the kit away.
    let mut other = scene.open(&gateway, "other", true);
    assert!(goal(&mut other, simple("desk", "dust")).0);
    other.finish(0);
    turn(&mut rpc, "And once more.");
    rpc.finish(0);
    let requests = gateway.requests();
    let given = [1, 4, 7, 10, 13].map(|at| {
        let told = requests[at]["input"].to_string();
        assert!(told.contains("Count the teeth"), "{at}: {told}");
        told.matches(page).count()
    });
    assert_eq!(given, [0, 1, 0, 1, 1]);
}

#[test]
fn an_open_conversation_hears_what_another_did_to_its_goal() {
    let scene = Scene::new();
    let gateway = Gateway::new(vec![answer(), answer(), answer(), answer()]);
    let mut rpc = scene.open(&gateway, "one", false);
    assert!(goal(&mut rpc, simple("quay", "sweep")).0);
    turn(&mut rpc, "Go on.");
    let mut other = scene.open(&gateway, "two", false);
    assert!(goal(&mut other, begin("quay", "sweep")).0);
    turn(&mut rpc, "And now?");
    assert!(goal(&mut other, json!({"close":{"goal":"quay"}})).0);
    other.finish(0);
    turn(&mut rpc, "Anything left?");
    turn(&mut rpc, "Good night.");
    rpc.finish(0);
    let requests = gateway.requests();
    let heard = |part: &str| -> Vec<usize> {
        (requests.iter())
            .map(|request| request["input"].to_string().matches(part).count())
            .collect()
    };
    assert_eq!(heard("- sweep: ready"), [1, 1, 1, 1]);
    assert_eq!(heard("- sweep: running"), [0, 1, 1, 1]);
    assert_eq!(
        heard("No goal is open in this project any more."),
        [0, 0, 1, 1]
    );
}

#[test]
fn a_step_with_a_long_name_still_has_a_child_of_its_own() {
    let scene = Scene::new();
    let step = "core-slot/fleet-auto-placement-and-approval/green";
    let named = format!("placement-of-work:{step}");
    let gateway = Gateway::new(vec![child("split", &named, "edit"), answer(), answer()]);
    let mut rpc = scene.open(&gateway, "job", false);
    let (ok, text) = goal(&mut rpc, simple("quay", &"s".repeat(196)));
    assert!(!ok && text.contains("longer than 200"), "{text}");
    assert!(goal(&mut rpc, simple("placement-of-work", step)).0);
    assert!(goal(&mut rpc, begin("placement-of-work", step)).0);
    turn(&mut rpc, "Split it.");
    rpc.finish(0);
    let told = gateway.requests()[1]["input"].to_string();
    assert!(told.contains("Work for placement-of-work"), "{told}");
}

#[test]
fn one_of_two_goals_that_closes_is_news_too() {
    let scene = Scene::new();
    let gateway = Gateway::new(vec![answer(), answer(), answer()]);
    let mut rpc = scene.open(&gateway, "one", false);
    for name in ["quay", "desk"] {
        assert!(goal(&mut rpc, simple(name, "sweep")).0);
    }
    turn(&mut rpc, "Go on.");
    let mut other = scene.open(&gateway, "two", false);
    assert!(goal(&mut other, json!({"close":{"goal":"desk"}})).0);
    other.finish(0);
    turn(&mut rpc, "And now?");
    turn(&mut rpc, "Good night.");
    rpc.finish(0);
    let requests = gateway.requests();
    let count = |at: usize, part: &str| requests[at]["input"].to_string().matches(part).count();
    // The goal that is left is told once more, without the other one.
    assert_eq!([0, 1, 2].map(|at| count(at, "Goal quay:")), [2, 3, 3]);
    assert_eq!([0, 1, 2].map(|at| count(at, "Goal desk:")), [1, 1, 1]);
}

#[test]
fn another_call_with_the_same_id_proves_nothing_for_a_command() {
    let scene = Scene::new();
    let gateway = Gateway::new(vec![
        shell("same", "test -e assigned"),
        call("same", "read", json!({"path":"crane.txt"})),
        answer(),
        shell("same", "test -e assigned"),
        shell("same", "test -e crane.txt"),
        answer(),
    ]);
    let mut rpc = scene.open(&gateway, "job", false);
    let step = json!({"id":"sweep","task":"Assign","done_when":["It is there (test)"]});
    let open = json!({"open":{"name":"quay","goal":"Berths","steps":[step]}});
    assert!(goal(&mut rpc, open).0);
    for words in ["Try it.", "And once more."] {
        assert!(goal(&mut rpc, begin("quay", "sweep")).0);
        let (_, ended) = turn(&mut rpc, words);
        assert_eq!(
            outcomes(&ended),
            [("same", "failed"), ("same", "done")],
            "{words}"
        );
        let done = json!({"goal":"quay","step":"sweep","run":"test -e assigned"});
        let (ok, text) = goal(&mut rpc, json!({"done":done}));
        assert!(ok && text.contains("sweep: failed"), "{text}");
        let again = json!({"again":{"goal":"quay","step":"sweep"}});
        assert!(goal(&mut rpc, again).0);
    }
    rpc.finish(0);
}

#[test]
fn a_conversation_in_a_deeper_folder_finishes_the_same_goal() {
    let scene = Scene::new();
    fs::write(scene.work.join("apps/desk/offer.md"), "# Offer\n").unwrap();
    let gateway = Gateway::new(vec![shell("check", "test -e offer.md"), answer()]);
    let mut rpc = scene.open(&gateway, "top", false);
    let (ok, text) = goal(&mut rpc, json!({"open":{"name":"quay","cards":[FIRST]}}));
    assert!(ok, "{text}");
    let skill = scene.work.join(".agents/skills/offers");
    fs::create_dir_all(&skill).unwrap();
    let page = "---\nname: offers\ndescription: Write an offer.\n---\nName the price first.\n";
    fs::write(skill.join("SKILL.md"), page).unwrap();
    let lines = ["It is there (file)", "So is the map (file)"];
    let step = json!({"id":"write","task":"Write","done_when":lines,"skills":["offers"]});
    let open = json!({"open":{"name":"letter","goal":"An offer","steps":[step]}});
    assert!(goal(&mut rpc, open).0);
    let before = goal(&mut rpc, json!("status")).1;
    rpc.finish(0);

    let mut rpc = scene.open_in("apps/desk", &gateway, "deeper", false);
    assert_eq!(goal(&mut rpc, json!("status")).1, before);
    // The page of the project is there as well.
    let (ok, text) = goal(&mut rpc, begin("letter", "write"));
    assert!(ok, "{text}");
    // A file is named from here or from the top of the project.
    let files = ["offer.md", ".design-map/map.json"];
    let done = json!({"goal":"letter","step":"write","files":files});
    let (ok, text) = goal(&mut rpc, json!({"done":done}));
    assert!(ok, "{text}");
    assert!(goal(&mut rpc, begin("quay", FIRST)).0);
    turn(&mut rpc, "Check it.");
    let told = gateway.requests()[0]["input"].to_string();
    assert!(told.contains("Name the price first."), "{told}");
    let done = json!({"goal":"quay","step":FIRST,"run":"test -e offer.md"});
    assert!(goal(&mut rpc, json!({"done":done})).0);
    let (ok, text) = goal(&mut rpc, json!({"accept":{"goal":"quay"}}));
    assert!(ok, "{text}");
    rpc.finish(0);
}

#[test]
fn a_run_that_was_cut_takes_back_what_the_one_before_it_showed() {
    let scene = Scene::new();
    let command = "if [ -e slow ]; then sleep 60; fi";
    let gateway = Gateway::new(vec![
        shell("first", command),
        answer(),
        // The stop leaves no time for an answer.
        shell("second", command),
        shell("third", command),
        answer(),
    ]);
    let mut rpc = scene.open(&gateway, "job", false);
    let step = json!({"id":"sweep","task":"Sweep","done_when":["It works (test)"]});
    let open = json!({"open":{"name":"quay","goal":"Berths","steps":[step]}});
    assert!(goal(&mut rpc, open).0);
    assert!(goal(&mut rpc, begin("quay", "sweep")).0);
    turn(&mut rpc, "Check it.");
    fs::write(scene.work.join("slow"), "").unwrap();
    rpc.send(json!({"type":"prompt","id":IDS.fetch_add(1, Relaxed),"text":"Again."}));
    let deadline = Instant::now() + Duration::from_secs(15);
    let run = loop {
        let event = rpc.next_event(deadline);
        if event["type"] == "tool_started" {
            break event["run"].clone();
        }
    };
    rpc.send(json!({"type":"stop","id":IDS.fetch_add(1, Relaxed),"run":run}));
    while rpc.next_event(deadline)["type"] != "stopped" {}
    let done = json!({"done":{"goal":"quay","step":"sweep","run":command}});
    let (ok, text) = goal(&mut rpc, done.clone());
    assert!(!ok && text.contains("No run of"), "{text}");
    fs::remove_file(scene.work.join("slow")).unwrap();
    turn(&mut rpc, "And now?");
    let (ok, text) = goal(&mut rpc, done);
    assert!(ok, "{text}");
    rpc.finish(0);
}

/// Answers every question of a batch: yes, and the third of any options.
fn judge(answers: bool) -> Gateway {
    Gateway::routed(1000, move |request| {
        if !answers {
            return Some("unavailable".into());
        }
        let request: Value = serde_json::from_slice(request).unwrap();
        let questions = request["questions"].as_object().unwrap();
        let all: serde_json::Map<_, _> = (questions.iter())
            .map(|(name, question)| {
                let answer = match question["type"].as_str().unwrap() {
                    "noul" => json!({"type":"noul","noul":0.95}),
                    _ => {
                        let options = question["criteria"].as_object().unwrap();
                        let share = |at| if at == 2 { 1.0 } else { 0.0 };
                        let shares: serde_json::Map<_, _> = (options.keys().enumerate())
                            .map(|(at, name)| (name.clone(), json!(share(at))))
                            .collect();
                        let chosen = options.keys().nth(2).unwrap();
                        json!({"type":"choice","choice":chosen,"confidence":1.0,
                            "probabilities":shares})
                    }
                };
                (name.clone(), answer)
            })
            .collect();
        let usage = json!({"input_tokens":1,"output_tokens":1,"cost":0.0});
        Some(json!({"model":"Clef","answers":all,"usage":usage}).to_string())
    })
}

#[test]
fn a_judge_suggests_who_does_a_step_and_neither_starts_nor_permits_it() {
    const ADVICE: &str = "Suggestion for a child on sweep";
    for (answers, lines) in [(true, 1), (false, 0)] {
        let scene = Scene::new();
        let judge = judge(answers);
        let gateway = Gateway::new(vec![
            answer(),
            child("made", "quay:sweep", "read_only"),
            answer(),
            answer(),
        ]);
        let url = judge.base_url();
        let set = [
            ("PSYCHE_JUDGMENT_URL", url.as_str()),
            ("PSYCHE_JUDGMENT_MODEL", "Clef"),
        ];
        let mut rpc = scene.open_with(&set, &gateway, "job", true);
        let steps = json!([
            {"id":"sweep","task":"The secret recipe","done_when":["Tidy (look)"]},
            {"id":"show","task":"Show it","needs":["sweep"],"done_when":["Seen (look)"]},
        ]);
        let open = json!({"open":{"name":"quay","goal":"Tidy","steps":steps}});
        assert!(goal(&mut rpc, open).0);
        assert!(judge.requests().is_empty());
        let (ok, text) = goal(&mut rpc, begin("quay", "sweep"));
        assert!(ok && text.contains("- sweep: running"), "{text}");
        assert_eq!(text.matches(ADVICE).count(), lines, "{text}");
        let sent = judge.requests();
        assert_eq!(sent.len(), 1);
        let sent = sent[0].to_string();
        assert!(sent.contains("sweep") && !sent.contains("secret recipe"));
        // The model hears it, and nothing runs until the model itself asks.
        assert_eq!(turn(&mut rpc, "Look at it.").0, 0);
        assert_eq!(gateway.requests().len(), 1);
        let told = gateway.requests()[0]["input"].to_string();
        assert_eq!(told.matches(ADVICE).count(), lines, "{told}");
        assert_eq!(told.matches("effort high").count(), lines, "{told}");
        // The call still needs its own permission.
        let (asked, ended) = turn(&mut rpc, "Go on.");
        assert_eq!((asked, outcomes(&ended)), (1, vec![("made", "done")]));
        rpc.finish(0);
    }
}

#[test]
fn a_claim_without_a_result_is_shown_as_advice_and_changes_no_answer() {
    let said = |text: &str| {
        let item = json!({"type":"message","role":"assistant",
            "content":[{"type":"output_text","text":text}]});
        let event = json!({"type":"response.completed","response":{"output":[item]}});
        format!("data: {event}\n\n")
    };
    let scene = Scene::new();
    let claim = "I ran the tests.";
    let gateway = Gateway::new(vec![
        said(claim),
        said("The crane has slow gears."),
        shell("made", "true"),
        said(claim),
        shell("one", "false"),
        shell("two", "false"),
        shell("three", "false"),
        said("It fails."),
    ]);
    let mut rpc = scene.open(&gateway, "job", false);
    let mut advised = |text: &str| {
        rpc.send(json!({"type":"prompt","id":IDS.fetch_add(1, Relaxed),"text":text}));
        let deadline = Instant::now() + Duration::from_secs(60);
        let (mut advice, mut started, mut ended) = (Vec::new(), 0, 0);
        loop {
            let event = rpc.next_event(deadline);
            match event["type"].as_str().unwrap() {
                "advice" => {
                    let text = event["text"].as_str().unwrap();
                    // It stands right before the call it is about.
                    assert!(!text.contains("failed twice") || started == 2);
                    advice.push(text.to_owned());
                }
                "tool_started" => started += 1,
                "tool_ended" => ended += 1,
                "permission" => panic!("{event}"),
                "done" => return (advice, ended, event["answer"].as_str().unwrap().to_owned()),
                _ => {}
            }
        }
    };
    let (advice, _, answer) = advised("Test it.");
    assert_eq!(answer, claim);
    assert!(
        advice.len() == 1 && advice[0].contains("no tool result"),
        "{advice:?}"
    );
    assert_eq!(advised("Why is it slow?").0, Vec::<String>::new());
    assert_eq!(advised("Test it now.").0, Vec::<String>::new());
    // The third failure in a row is named, and the call runs all the same.
    let (advice, ended, _) = advised("Once more.");
    assert_eq!(ended, 3);
    assert!(
        advice.len() == 1 && advice[0].contains("failed twice"),
        "{advice:?}"
    );
    rpc.finish(0);
    assert_eq!(gateway.requests().len(), 8);
}

/// Says yes to the questions of a batch that `yes` picks and no to the others. Of
/// any options it takes the one at `option`.
fn picking(yes: fn(&str) -> bool, option: usize) -> Gateway {
    Gateway::routed(1000, move |request| {
        let request: Value = serde_json::from_slice(request).unwrap();
        let questions = request["questions"].as_object().unwrap();
        let answer = |question: &Value| match question["type"].as_str().unwrap() {
            "noul" => {
                let sure = if yes(&question.to_string()) {
                    0.95
                } else {
                    0.02
                };
                json!({"type":"noul","noul":sure})
            }
            _ => {
                let options = question["criteria"].as_object().unwrap();
                let shares: serde_json::Map<_, _> = (options.keys().enumerate())
                    .map(|(at, name)| (name.clone(), json!(if at == option { 1.0 } else { 0.0 })))
                    .collect();
                let chosen = options.keys().nth(option).unwrap();
                json!({"type":"choice","choice":chosen,"confidence":1.0,"probabilities":shares})
            }
        };
        let all: serde_json::Map<_, _> = (questions.iter())
            .map(|(name, question)| (name.clone(), answer(question)))
            .collect();
        let usage = json!({"input_tokens":1,"output_tokens":1,"cost":0.0});
        Some(json!({"model":"Clef","answers":all,"usage":usage}).to_string())
    })
}

fn said(text: &str) -> String {
    let item = json!({"type":"message","role":"assistant",
        "content":[{"type":"output_text","text":text}]});
    let event = json!({"type":"response.completed","response":{"output":[item]}});
    format!("data: {event}\n\n")
}

/// The advice of one turn: everything until its end and `more` lines after it.
fn advice(rpc: &mut Rpc, text: &str, lines: usize) -> (Vec<String>, String) {
    rpc.send(json!({"type":"prompt","id":IDS.fetch_add(1, Relaxed),"text":text}));
    let deadline = Instant::now() + Duration::from_secs(60);
    let (mut told, mut done) = (Vec::new(), None);
    loop {
        if let Some(answer) = &done
            && told.len() >= lines
        {
            return (told, String::clone(answer));
        }
        let event = rpc.next_event(deadline);
        match event["type"].as_str().unwrap() {
            "advice" => {
                let text = event["text"].as_str().unwrap();
                // Only the line about the next answers names an effort for a screen.
                let suggests = text.starts_with("Effort `high`").then_some("high");
                assert_eq!(event["effort"].as_str(), suggests, "{event}");
                told.push(text.to_owned());
            }
            "done" => done = Some(event["answer"].as_str().unwrap().to_owned()),
            "error" | "failed" | "permission" => panic!("{event}"),
            _ => {}
        }
    }
}

#[test]
fn the_judge_reads_an_answer_after_it_is_out_and_only_adds_a_line() {
    // The local rules know only a few plain wordings.
    for (answer, asked, line) in [
        (
            "All the tests passed when I tried them.",
            "no call in the list can have done it",
            "no tool result",
        ),
        (
            "테스트는 모두 통과한 상태예요.",
            "no call in the list can have done it",
            "no tool result",
        ),
        (
            "The gate is the cause, so that gets fixed right away.",
            "end by announcing work",
            "nothing is running",
        ),
        (
            "원인은 문이니 그것부터 손볼 차례네요.",
            "end by announcing work",
            "nothing is running",
        ),
    ] {
        let yes: fn(&str) -> bool = if asked.starts_with("end") {
            |question| question.contains("end by announcing work")
        } else {
            |question| question.contains("can have done it")
        };
        for judge in [Some(picking(yes, 1)), None] {
            let scene = Scene::new();
            let gateway = Gateway::new(vec![said(answer), said("Fine.")]);
            let lines = usize::from(judge.is_some());
            let judge = judge.unwrap_or_else(|| Gateway::routed(1000, |_| Some("away".into())));
            let url = judge.base_url();
            let set = [
                ("PSYCHE_JUDGMENT_URL", url.as_str()),
                ("PSYCHE_JUDGMENT_MODEL", "Clef"),
            ];
            let mut rpc = scene.open_with(&set, &gateway, "job", false);
            let (told, shown) = advice(&mut rpc, "Test it.", lines);
            assert_eq!(shown, answer);
            assert_eq!(told.len(), lines, "{told:?}");
            assert!(told.iter().all(|text| text.contains(line)), "{told:?}");
            rpc.finish(0);
            let asked = (judge.requests().iter()).any(|r| r.to_string().contains(answer));
            // Nothing goes on by itself.
            assert!(asked && gateway.requests().len() == 1);
        }
    }
}

#[test]
fn an_answer_that_only_announces_work_is_noticed_without_a_judge() {
    let scene = Scene::new();
    let gateway = Gateway::new(vec![
        said("I found it. Let me fix it now."),
        said("원인을 찾았습니다. 이제 수정하겠습니다."),
        said("테스트를 실행했습니다."),
        said("확인해 주시면 바로 수정하겠습니다."),
    ]);
    let mut rpc = scene.open(&gateway, "job", false);
    for line in ["nothing is running", "nothing is running", "no tool result"] {
        let (told, _) = advice(&mut rpc, "Fix it.", 1);
        assert!(told.len() == 1 && told[0].contains(line), "{told:?}");
    }
    assert!(advice(&mut rpc, "Fix it.", 0).0.is_empty());
    rpc.finish(0);
    assert_eq!(gateway.requests().len(), 4);
}

#[test]
fn another_effort_is_only_suggested_and_only_once() {
    let scene = Scene::new();
    let judge = picking(|_| false, 2);
    let gateway = Gateway::new(vec![answer(), answer(), answer()]);
    let url = judge.base_url();
    let set = [
        ("PSYCHE_JUDGMENT_URL", url.as_str()),
        ("PSYCHE_JUDGMENT_MODEL", "Clef"),
    ];
    let mut rpc = scene.open_with(&set, &gateway, "job", false);
    rpc.send(json!({"type":"change_model","id":IDS.fetch_add(1, Relaxed),"effort":"low"}));
    let (told, _) = advice(&mut rpc, "Prove that no berth is given twice.", 1);
    assert!(
        told[0].contains("Effort `high`") && told[0].contains("Nothing was changed"),
        "{told:?}"
    );
    for _ in 0..2 {
        assert!(advice(&mut rpc, "And with two cranes?", 0).0.is_empty());
    }
    rpc.finish(0);
    for request in gateway.requests() {
        assert_eq!(request["reasoning"]["effort"], "low", "{request}");
    }
}

#[test]
fn a_child_that_leaves_its_worker_open_runs_as_asked_beside_a_suggestion() {
    let open = |args: Value| call("made", "delegate", args);
    let plain = json!({"name":"gears","task":"Count the teeth.","mode":"read_only"});
    let mut chosen = plain.clone();
    chosen["effort"] = "low".into();
    for (args, lines) in [(plain, 1), (chosen, 0)] {
        let scene = Scene::new();
        // "ordinary" for the message, and the effort `high` for the child.
        let judge = picking(|question| question.contains("Should we delegate"), 2);
        let gateway = Gateway::new(vec![open(args), answer(), answer()]);
        let url = judge.base_url();
        let set = [
            ("PSYCHE_JUDGMENT_URL", url.as_str()),
            ("PSYCHE_JUDGMENT_MODEL", "Clef"),
        ];
        let mut rpc = scene.open_with(&set, &gateway, "job", false);
        let (told, _) = advice(&mut rpc, "Look at it.", lines + 1);
        let about = |text: &&String| text.contains("the child \"gears\"");
        assert_eq!(told.iter().filter(about).count(), lines, "{told:?}");
        assert!(
            told.iter()
                .filter(about)
                .all(|text| text.contains("effort `high`"))
        );
        rpc.finish(0);
        // The child was sent as the call asked for it.
        let sent = gateway.requests();
        assert_eq!(sent.len(), 3);
        assert_ne!(sent[1]["reasoning"]["effort"], "high", "{}", sent[1]);
    }
}

/// Every line that a test has to prove, in a goal with one step.
fn tested(rpc: &mut Rpc) {
    let step = json!({"id":"sweep","task":"Sweep","done_when":["It works (test)"]});
    let open = json!({"open":{"name":"quay","goal":"Berths","steps":[step]}});
    assert!(goal(rpc, open).0);
    assert!(goal(rpc, begin("quay", "sweep")).0);
}

fn ran(command: &str) -> Value {
    json!({"done":{"goal":"quay","step":"sweep","run":command}})
}

#[test]
fn a_command_that_the_child_of_a_step_ran_proves_it_and_its_word_does_not() {
    let scene = Scene::new();
    let command = "test -e crane.txt";
    let gateway = Gateway::new(vec![
        // One child only says so.
        child("talks", "quay:sweep", "edit"),
        answer(),
        answer(),
        // Another one runs it for something else.
        child("other", "polish", "edit"),
        shell("elsewhere", command),
        answer(),
        answer(),
        child("works", "sweep", "edit"),
        shell("within", command),
        answer(),
        answer(),
    ]);
    let mut rpc = scene.open(&gateway, "job", false);
    tested(&mut rpc);
    for words in ["Split it.", "Polish it."] {
        turn(&mut rpc, words);
        let (ok, text) = goal(&mut rpc, ran(command));
        assert!(!ok && text.contains("No run of"), "{words}: {text}");
    }
    turn(&mut rpc, "Split it again.");
    let (ok, text) = goal(&mut rpc, ran(command));
    assert!(ok && text.contains("until you accept it"), "{text}");
    rpc.finish(0);
}

#[test]
fn the_newest_run_counts_whether_the_conversation_or_the_child_made_it() {
    let scene = Scene::new();
    let command = "test ! -e spoiled";
    let gateway = Gateway::new(vec![
        shell("first", command),
        answer(),
        child("works", "sweep", "edit"),
        shell("within", command),
        answer(),
        answer(),
    ]);
    let mut rpc = scene.open(&gateway, "job", false);
    tested(&mut rpc);
    turn(&mut rpc, "Check it.");
    fs::write(scene.work.join("spoiled"), "").unwrap();
    turn(&mut rpc, "Let a child check it.");
    let (ok, text) = goal(&mut rpc, ran(command));
    assert!(ok && text.contains("sweep: failed"), "{text}");
    rpc.finish(0);
}

#[test]
fn what_a_child_tried_in_a_copy_proves_nothing_about_the_project() {
    let scene = Scene::new();
    let gateway = Gateway::new(vec![
        child("tries", "sweep", "edit"),
        shell("makes", "touch made && test -e made"),
        answer(),
        answer(),
    ]);
    let mut rpc = scene.open(&gateway, "job", false);
    tested(&mut rpc);
    door(&mut rpc, "dc");
    turn(&mut rpc, "Try it.");
    let (ok, text) = goal(&mut rpc, ran("touch made && test -e made"));
    assert!(!ok && text.contains("disposable copy"), "{text}");
    assert!(!scene.work.join("made").exists());
    rpc.finish(0);
}

#[test]
fn a_child_folds_a_long_log_and_reads_back_its_own_journal_alone() {
    use std::os::unix::fs::PermissionsExt;
    let scene = Scene::new();
    let make = scene.work.join("make");
    let script =
        "#!/bin/sh\ni=0\nwhile [ $i -lt 400 ]; do i=$((i+1)); echo \"  CC berth-$i.o\"; done\n";
    fs::write(&make, script).unwrap();
    fs::set_permissions(&make, fs::Permissions::from_mode(0o755)).unwrap();
    let look = |id: &str, query: &str| call(id, "look_back", json!({"query":query}));
    let gateway = Gateway::new(vec![
        child("split", "builder", "edit"),
        shell("build", "./make all"),
        look("own", "berth-200.o"),
        look("parents", "harbourmaster"),
        answer(),
        answer(),
    ]);
    let mut rpc = scene.open(&gateway, "job", false);
    let (asked, _) = turn(&mut rpc, "Only the harbourmaster knows this.");
    assert_eq!(asked, 0);
    rpc.finish(0);
    let requests = gateway.requests();
    let tools = requests[1]["tools"].as_array().unwrap();
    assert!(tools.iter().any(|tool| tool["name"] == "look_back"));
    assert!(!tools.iter().any(|tool| tool["name"] == "delete_messages"));
    let log = result(&requests[2], "build");
    assert!(!log.contains("berth-200.o") && log.contains("berth-400.o"));
    assert!(log.contains("look_back"), "{log}");
    assert!(result(&requests[3], "own").contains("CC berth-200.o"));
    let other = result(&requests[4], "parents");
    assert!(other.contains("No match"), "{other}");
}
