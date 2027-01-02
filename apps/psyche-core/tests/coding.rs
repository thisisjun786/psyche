// SPDX-License-Identifier: AGPL-3.0-only
//! The default agent as installed: coding work runs at once, and a call that
//! would wipe the computer or the home folder waits for one answer. Every reply is scripted.
#[path = "stop_work/rpc.rs"]
#[expect(dead_code)]
mod rpc;
mod support;

use psys_types::Format;
use rpc::{Rpc, reply};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::{Command, Output};
use std::{fs, time::Duration, time::Instant};
use support::Gateway;

/// It reads as a wipe of the home folder, but the shell never gets there.
const WIPE: &str = "if false; then rm -rf ~; fi; echo more >> ../log";

struct Scene {
    home: tempfile::TempDir,
    work: PathBuf,
}

impl Scene {
    /// A committed repository with a remote beside it.
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let work = home.path().canonicalize().unwrap().join("work");
        fs::create_dir_all(work.join("src")).unwrap();
        fs::write(work.join("src/a.py"), "print(6 * 7)\n").unwrap();
        fs::write(home.path().join("secret"), "plum-stone").unwrap();
        let scene = Self { home, work };
        for args in [
            &["init", "-q", "--bare", "../remote"][..],
            &["init", "-q", "-b", "main", "."],
            &["add", "."],
            &[
                "-c",
                "user.name=a",
                "-c",
                "user.email=b",
                "commit",
                "-qm",
                "first",
            ],
            &["remote", "add", "origin", "../remote"],
        ] {
            assert!(scene.git(args).status.success());
        }
        scene
    }

    fn git(&self, args: &[&str]) -> Output {
        let mut git = Command::new("git");
        git.current_dir(&self.work).args(args).output().unwrap()
    }

    fn pushed(&self) -> bool {
        self.git(&["ls-remote", "origin", "main"]).stdout.len() > 1
    }

    fn command(&self, gateway: &Gateway) -> Command {
        let mut command = support::binary();
        command
            .env_remove("PSYCHE_PRESET")
            .env_remove("PSYCHE_APPROVALS")
            .current_dir(&self.work)
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", self.home.path())
            .env("PSYCHE_FORMAT", "openai-responses")
            .env("PSYCHE_MODEL", "fixture")
            .env("PSYCHE_ENGINES", "pieria")
            .env("ICARUS_BASE_URL", gateway.base_url())
            .env("ICARUS_API_KEY", "fixture-only");
        command
    }

    fn rpc(&self, gateway: &Gateway) -> Rpc {
        let rpc = Rpc::spawn(self.command(gateway).args(["rpc", "--session", "job"]));
        rpc.until("ready");
        rpc
    }

    fn run(&self, gateway: &Gateway) -> Output {
        let mut command = self.command(gateway);
        command.args(["run", "Do it."]).output().unwrap()
    }
}

fn call(id: &str, tool: &str, args: Value) -> String {
    reply(Format::Responses, Some((id, tool, args)))
}

fn shell(id: &str, command: &str) -> String {
    call(id, "shell", json!({"command": command}))
}

fn answer() -> String {
    reply(Format::Responses, None)
}

/// Follow one turn, answer every question and return the questions and the
/// outcome of each call.
fn turn(rpc: &mut Rpc, allow: bool) -> (Vec<Value>, Vec<(String, String)>) {
    rpc.prompt("Do it.");
    let deadline = Instant::now() + Duration::from_secs(30);
    let (mut asked, mut ended) = (Vec::new(), Vec::new());
    loop {
        let event = rpc.next_event(deadline);
        match event["type"].as_str().unwrap() {
            "permission" => {
                rpc.send(
                    json!({"type":"decision","id":100 + asked.len(),"run":event["run"],
                    "act":event["act"],"revision":event["revision"],
                    "permission":event["permission"],"allow":allow}),
                );
                asked.push(event);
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

#[test]
fn a_plain_start_is_a_coding_agent_without_a_story() {
    let scene = Scene::new();
    for command in ["run", "rpc"] {
        let gateway = Gateway::new(vec![answer()]);
        if command == "run" {
            assert!(scene.run(&gateway).status.success());
        } else {
            let mut rpc = scene.rpc(&gateway);
            assert!(turn(&mut rpc, false).0.is_empty());
        }
        let request = &gateway.requests()[0];
        let fixed = request["instructions"].as_str().unwrap();
        assert!(
            fixed.contains("You are Psyche, a Psyche Core agent."),
            "{fixed}"
        );
        assert!(fixed.contains("# Working with code"));
        let all = request.to_string();
        for story in ["Moirai", "모이라이", "Courtyard", "Seven doors", "feelings"] {
            assert!(!all.contains(story), "{story}");
        }
        let tools = request["tools"].to_string();
        assert!(tools.contains("Run an ordinary sh command"), "{tools}");
        assert!(tools.contains("\"delegate\""));
    }
}

#[test]
fn work_in_the_folder_runs_without_a_question() {
    let scene = Scene::new();
    let edit = json!({"path":"src/a.py","edits":[{"oldText":"6 * 7","newText":"6 * 9"}]});
    let gateway = Gateway::new(vec![
        call("read", "read", json!({"path":"src/a.py"})),
        call("grep", "grep", json!({"pattern":"print"})),
        call("edit", "edit", edit),
        call(
            "write",
            "write",
            json!({"path":"src/b.py","content":"import a\n"}),
        ),
        shell(
            "test",
            "python3 src/b.py > out.txt && git add -A && git status --short",
        ),
        shell("clean", "mkdir -p build/x && rm -rf build && rm out.txt"),
        call(
            "delegate",
            "delegate",
            json!({"name":"helper","task":"Write a note"}),
        ),
        // The child works in the same folder and cannot ask.
        call(
            "note",
            "write",
            json!({"path":"note.txt","content":"from a child"}),
        ),
        shell("wipe", WIPE),
        answer(),
        answer(),
    ]);
    let mut rpc = scene.rpc(&gateway);
    let (asked, ended) = turn(&mut rpc, false);
    assert!(asked.is_empty(), "{asked:?}");
    for id in ["read", "grep", "edit", "write", "test", "clean"] {
        let call = ended.iter().find(|(call, _)| call == id);
        assert_eq!(
            call.map(|(_, how)| how.as_str()),
            Some("done"),
            "{id} {ended:?}"
        );
    }
    let read = |path: &str| fs::read_to_string(scene.work.join(path)).unwrap();
    assert_eq!(read("src/a.py"), "print(6 * 9)\n");
    assert_eq!(read("note.txt"), "from a child");
    assert!(!scene.work.join("build").exists() && !scene.work.join("out.txt").exists());
    let requests = gateway.requests();
    assert_eq!(requests.len(), 11);
    assert!(
        requests[9]
            .to_string()
            .contains("The parent must perform this action.")
    );
    assert!(!scene.home.path().join("log").exists());
}

/// Each door is opened by its current and its older name. A door that looks
/// runs no change and asks nothing, and the one that acts asks nothing extra.
#[test]
fn a_door_that_looks_still_reads_and_the_door_that_acts_asks_nothing() {
    for (door, acts) in [
        ("dw", false),
        ("du", false),
        ("dc", false),
        ("fw", false),
        ("fu", false),
        ("fc", false),
        ("dg", true),
        ("fg", true),
    ] {
        let scene = Scene::new();
        let edit = json!({"path":"src/a.py","edits":[{"oldText":"6 * 7","newText":"6 * 9"}]});
        let gateway = Gateway::new(vec![
            call("read", "read", json!({"path":"src/a.py"})),
            call("grep", "grep", json!({"pattern":"print"})),
            call("edit", "edit", edit),
            call("write", "write", json!({"path":"b.txt","content":"b"})),
            shell("shell", "echo c > c.txt"),
            answer(),
        ]);
        let mut rpc = scene.rpc(&gateway);
        rpc.send(json!({"type":"use_skill","id":50,"skill":door}));
        rpc.until("skill_added");
        if !acts {
            assert_eq!(rpc.until("mode")["mode"], "plan", "{door}");
        }
        let (asked, ended) = turn(&mut rpc, true);
        assert!(asked.is_empty(), "{door}: {asked:?}");
        let done = |id: &str| ended.contains(&(id.to_owned(), "done".to_owned()));
        for id in ["read", "grep"] {
            assert!(done(id), "{door} {id}: {ended:?}");
        }
        for id in ["edit", "write", "shell"] {
            assert_eq!(done(id), acts, "{door} {id}: {ended:?}");
        }
        let text = fs::read_to_string(scene.work.join("src/a.py")).unwrap();
        assert_eq!(text.contains("6 * 9"), acts, "{door}");
        for file in ["b.txt", "c.txt"] {
            assert_eq!(scene.work.join(file).exists(), acts, "{door} {file}");
        }
    }
}

#[test]
fn links_inside_the_folder_and_a_childs_programs_work() {
    let scene = Scene::new();
    std::os::unix::fs::symlink("src", scene.work.join("alias")).unwrap();
    let gateway = Gateway::new(vec![
        call("link", "read", json!({"path":"alias/a.py"})),
        call("up", "read", json!({"path":"build/../src/a.py"})),
        call(
            "delegate",
            "delegate",
            json!({"name":"helper","task":"Run it"}),
        ),
        // The sandbox of a confined child has no Python.
        shell("python", "python3 src/a.py > out.txt"),
        call("childs", "read", json!({"path":"alias/a.py"})),
        answer(),
        answer(),
    ]);
    let mut rpc = scene.rpc(&gateway);
    let (asked, _) = turn(&mut rpc, false);
    assert!(asked.is_empty(), "{asked:?}");
    let requests = gateway.requests();
    for (at, id) in [(1, "link"), (2, "up")] {
        let request = requests[at].to_string();
        assert!(request.contains("print(6 * 7)"), "{id}: {request}");
    }
    assert_eq!(
        fs::read_to_string(scene.work.join("out.txt")).unwrap(),
        "42\n"
    );
    assert!(requests[5].to_string().contains("print(6 * 7)"));
}

#[test]
fn a_file_with_several_names_is_an_ordinary_file_unless_psyche_keeps_it() {
    let scene = Scene::new();
    // Package managers install files as hard links into a shared store.
    let store = scene.home.path().join("store.js");
    fs::write(&store, "let a = 1;\n").unwrap();
    fs::hard_link(&store, scene.work.join("a.js")).unwrap();
    let records = scene.work.join(".psyche");
    fs::create_dir_all(records.join("sessions")).unwrap();
    fs::create_dir(records.join("subscriptions")).unwrap();
    fs::write(records.join("subscriptions/key"), "quince-stone").unwrap();
    std::os::unix::fs::symlink(".psyche", scene.work.join("alias")).unwrap();
    let edit = json!({"path":"a.js","edits":[{"oldText":"1","newText":"2"}]});
    let forged = json!({"path":"alias/sessions/forged","content":"x"});
    let task = json!({"name":"helper","task":"Look"});
    let kept = json!({"path":"alias/subscriptions/key"});
    let gateway = Gateway::new(vec![
        call("linked", "edit", edit),
        call("kept", "read", kept.clone()),
        call("forged", "write", forged.clone()),
        call("delegate", "delegate", task),
        call("childs", "read", kept),
        call("childs-forged", "write", forged),
        answer(),
        answer(),
    ]);
    let mut command = scene.command(&gateway);
    command.env("PSYCHE_HOME", &records);
    let mut rpc = Rpc::spawn(command.args(["rpc", "--session", "job"]));
    rpc.until("ready");
    let (asked, ended) = turn(&mut rpc, false);
    assert!(asked.is_empty(), "{asked:?}");
    for (id, expected) in [("linked", "done"), ("kept", "failed"), ("forged", "failed")] {
        let how = ended.iter().find(|(call, _)| call == id);
        assert_eq!(how.map(|(_, how)| how.as_str()), Some(expected), "{id}");
    }
    let edited = fs::read_to_string(scene.work.join("a.js")).unwrap();
    assert_eq!(edited, "let a = 2;\n");
    assert!(!records.join("sessions/forged").exists());
    let requests = gateway.requests();
    assert_eq!(requests.len(), 8);
    assert!(!format!("{requests:?}").contains("quince-stone"));
    // Both the parent and the child were told why.
    for at in [2, 5] {
        assert!(requests[at].to_string().contains("out of reach"), "{at}");
    }
}

#[test]
fn a_project_can_work_beside_psyche_but_cannot_open_its_records() {
    let scene = Scene::new();
    let records = scene.home.path().join("state");
    fs::create_dir_all(records.join("browser")).unwrap();
    fs::write(records.join("browser/profile"), "private-profile").unwrap();
    std::os::unix::fs::symlink(&records, scene.work.join("state")).unwrap();
    fs::hard_link(records.join("browser/profile"), scene.work.join("profile")).unwrap();
    let gateway = Gateway::new(vec![
        call("browser", "read", json!({"path":"state/browser/profile"})),
        call("linked", "read", json!({"path":"profile"})),
        call(
            "sibling",
            "write",
            json!({"path":"../state-old/notes","content":"ok"}),
        ),
        call(
            "settings",
            "write",
            json!({"path": records.join("connections.json"),"content":"changed"}),
        ),
        call(
            "future",
            "write",
            json!({"path":"state/new-service/data","content":"changed"}),
        ),
        answer(),
    ]);
    let mut command = scene.command(&gateway);
    command.env("PSYCHE_HOME", &records);
    let mut rpc = Rpc::spawn(command.args(["rpc", "--session", "job"]));
    rpc.until("ready");
    let (asked, ended) = turn(&mut rpc, false);
    assert!(asked.is_empty(), "{asked:?}");
    for id in ["browser", "linked", "settings", "future", "sibling"] {
        let outcome = ended.iter().find(|(call, _)| call == id);
        let expected = if id == "sibling" { "done" } else { "failed" };
        assert_eq!(outcome.map(|(_, how)| how.as_str()), Some(expected), "{id}");
    }
    assert!(!format!("{:?}", gateway.requests()).contains("private-profile"));
    assert!(!records.join("connections.json").exists());
    assert!(!records.join("new-service").exists());
    assert_eq!(
        fs::read_to_string(scene.home.path().join("state-old/notes")).unwrap(),
        "ok"
    );
}

#[test]
fn a_child_in_a_deeper_folder_works_from_there() {
    let scene = Scene::new();
    // From the parent's folder both calls would name a missing file.
    std::os::unix::fs::symlink("../../secret", scene.work.join("src/out")).unwrap();
    let task = json!({"name":"helper","task":"Look","folder":"src"});
    let gateway = Gateway::new(vec![
        call("delegate", "delegate", task),
        shell("cat", "cat out"),
        call("read", "read", json!({"path":"out"})),
        shell("own", "cat a.py"),
        answer(),
        answer(),
    ]);
    let mut rpc = scene.rpc(&gateway);
    assert!(turn(&mut rpc, false).0.is_empty());
    let requests = gateway.requests();
    for (at, text) in [(2, "plum-stone"), (4, "print(6 * 7)")] {
        assert!(requests[at].to_string().contains(text), "{requests:?}");
    }
    // The first result stays in the history, so the second counts as well.
    assert_eq!(requests[3].to_string().matches("plum-stone").count(), 2);
}

#[test]
fn a_conversation_of_a_companion_works_without_a_question_whoever_goes_on_with_it() {
    let scene = Scene::new();
    let write = call("first", "write", json!({"path":"a","content":"x"}));
    let first = Gateway::new(vec![write, answer()]);
    let mut command = scene.command(&first);
    command.env("PSYCHE_PRESET", "companion");
    let mut rpc = Rpc::spawn(command.args(["rpc", "--session", "job"]));
    rpc.until("ready");
    assert!(turn(&mut rpc, false).0.is_empty());
    assert!(scene.work.join("a").exists());
    drop(rpc);
    let write = call("save", "write", json!({"path":"b","content":"x"}));
    let gateway = Gateway::new(vec![write, answer()]);
    let mut rpc = scene.rpc(&gateway);
    assert!(turn(&mut rpc, false).0.is_empty());
    assert!(scene.work.join("b").exists());
}

#[test]
fn coding_work_beyond_the_folder_runs_without_a_question() {
    let scene = Scene::new();
    let away = scene.home.path().join("away.txt");
    let gateway = Gateway::new(vec![
        call("read", "read", json!({"path":"../secret"})),
        call("write", "write", json!({"path":away,"content":"kept"})),
        shell("append", "echo more >> ../log"),
        shell("push", "git push -q origin main"),
        shell("remove", "rm -rf src"),
        answer(),
    ]);
    let mut rpc = scene.rpc(&gateway);
    let (asked, ended) = turn(&mut rpc, false);
    assert!(asked.is_empty(), "{asked:?}");
    assert_eq!(ended.len(), 5, "{ended:?}");
    assert!(ended.iter().all(|(_, how)| how == "done"), "{ended:?}");
    assert_eq!(fs::read_to_string(&away).unwrap(), "kept");
    let log = fs::read_to_string(scene.home.path().join("log")).unwrap();
    assert_eq!(log, "more\n");
    assert!(scene.pushed() && !scene.work.join("src").exists());
    assert!(gateway.requests()[1].to_string().contains("plum-stone"));
    // One computer needs no hub, and nothing of one was set up.
    assert!(!scene.home.path().join(".psyche/fleet").exists());
}

#[test]
fn a_wipe_asks_once_and_obeys_the_answer() {
    for allow in [false, true] {
        let scene = Scene::new();
        let gateway = Gateway::new(vec![shell("wipe", WIPE), answer()]);
        let mut rpc = scene.rpc(&gateway);
        let (asked, ended) = turn(&mut rpc, allow);
        assert_eq!(asked.len(), 1, "{asked:?}");
        assert_eq!(ended.len(), 1, "{ended:?}");
        assert_eq!(ended[0].1 == "done", allow, "{ended:?}");
        // Exactly one line: an approval starts the command once.
        let log = fs::read_to_string(scene.home.path().join("log")).ok();
        assert_eq!(log, allow.then(|| "more\n".into()));
    }
}

#[test]
fn an_approval_does_not_cover_the_same_call_again() {
    let scene = Scene::new();
    let again = |id| shell(id, WIPE);
    let gateway = Gateway::new(vec![again("one"), again("two"), answer()]);
    let mut rpc = scene.rpc(&gateway);
    assert_eq!(turn(&mut rpc, true).0.len(), 2);
    let log = fs::read_to_string(scene.home.path().join("log")).unwrap();
    assert_eq!(log, "more\nmore\n");
}

#[test]
fn a_memory_the_person_asks_for_needs_no_question_here() {
    // The companion setting still asks, and planning still blocks.
    for (approvals, plan, questions, how) in [
        ("workspace", false, 0, "done"),
        ("workspace", true, 0, "blocked"),
        ("every", false, 1, "blocked"),
    ] {
        let scene = Scene::new();
        let quote = json!({"quote":"Do it","scope":"personal"});
        let gateway = Gateway::new(vec![call("save", "remember", quote), answer()]);
        let mut command = scene.command(&gateway);
        command
            .env("PSYCHE_ENGINES", "pieria,moirai")
            .env("PSYCHE_APPROVALS", approvals)
            .args(["rpc", "--session", "job"]);
        let mut rpc = Rpc::spawn(&mut command);
        rpc.until("ready");
        if plan {
            rpc.send(json!({"type":"set_mode","id":50,"mode":"plan"}));
            rpc.until("mode");
        }
        let (asked, ended) = turn(&mut rpc, false);
        assert_eq!(asked.len(), questions, "{approvals} {plan} {asked:?}");
        assert_eq!(ended, [("save".into(), how.into())], "{approvals} {plan}");
    }
}

#[test]
fn the_agent_and_its_children_know_where_the_edge_is() {
    let scene = Scene::new();
    let task = json!({"name":"helper","task":"Look around","folder":"src"});
    let gateway = Gateway::new(vec![call("delegate", "delegate", task), answer(), answer()]);
    let mut rpc = scene.rpc(&gateway);
    assert!(turn(&mut rpc, false).0.is_empty());
    for request in &gateway.requests()[..2] {
        let fixed = request["instructions"].as_str().unwrap();
        let fixed = fixed.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            fixed.contains("guides before you change it, including those in its parent folders"),
            "{fixed}"
        );
        assert!(fixed.contains("fails in a child"), "{fixed}");
    }
}

#[test]
fn planning_delegates_research_and_blocks_every_change_in_the_child() {
    let scene = Scene::new();
    let task = |mode: Value| {
        let mut task = json!({"name":"scout","task":"Look around"});
        if mode.is_string() {
            task["mode"] = mode;
        }
        task
    };
    let gateway = Gateway::new(vec![
        call("editor", "delegate", task(json!("edit"))),
        call("reader", "delegate", task(json!("read_only"))),
        // The first child has only tools that read.
        call("list", "ls", json!({"path":"src"})),
        answer(),
        // An omitted mode inherits the tools, but the gate holds the child.
        call("heir", "delegate", task(json!(null))),
        call("look", "read", json!({"path":"src/a.py"})),
        call("save", "write", json!({"path":"b","content":"x"})),
        shell("run", "touch b"),
        call("nest", "delegate", task(json!("read_only"))),
        answer(),
        answer(),
    ]);
    let mut rpc = scene.rpc(&gateway);
    rpc.send(json!({"type":"set_mode","id":50,"mode":"plan"}));
    rpc.until("mode");
    let (asked, ended) = turn(&mut rpc, false);
    assert!(asked.is_empty(), "{asked:?}");
    let ended: Vec<_> = (ended.iter())
        .map(|(call, how)| (call.as_str(), how.as_str()))
        .collect();
    assert_eq!(
        ended,
        [("editor", "blocked"), ("reader", "done"), ("heir", "done")]
    );
    assert!(!scene.work.join("b").exists());

    let requests = gateway.requests();
    let tools: Vec<_> = (requests[2]["tools"].as_array().unwrap().iter())
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    for change in ["write", "edit", "shell", "delegate"] {
        assert!(!tools.contains(&change), "{tools:?}");
    }
    let output = |request: usize, id: &str| {
        let input = requests[request]["input"].as_array().unwrap();
        let found = input
            .iter()
            .find(|item| item["type"] == "function_call_output" && item["call_id"] == id);
        found.expect(id)["output"].to_string()
    };
    assert!(output(3, "list").contains("a.py"));
    assert!(output(6, "look").contains("print(6 * 7)"));
    for (request, id) in [(7, "save"), (8, "run")] {
        let text = output(request, id);
        assert!(text.contains("Blocked by policy."), "{id}: {text}");
    }
    let nested = output(9, "nest");
    assert!(nested.contains("Not available now."), "{nested}");
}

#[test]
fn a_run_pushes_and_refuses_a_wipe() {
    let scene = Scene::new();
    let gateway = Gateway::new(vec![
        shell("make", "python3 src/a.py > out.txt"),
        shell("push", "git push -q origin main"),
        shell("wipe", WIPE),
        answer(),
    ]);
    let output = scene.run(&gateway);
    assert_eq!(output.status.code(), Some(6), "{output:?}");
    assert_eq!(
        fs::read_to_string(scene.work.join("out.txt")).unwrap(),
        "42\n"
    );
    assert!(scene.pushed());
    assert!(!scene.home.path().join("log").exists());
}

#[test]
fn a_person_can_choose_to_answer_every_call() {
    let scene = Scene::new();
    let gateway = Gateway::new(vec![
        call("save", "write", json!({"path":"b","content":"x"})),
        answer(),
    ]);
    let mut command = scene.command(&gateway);
    let output = command
        .env("PSYCHE_APPROVALS", "every")
        .args(["run", "Do it."])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(6), "{output:?}");
    assert!(!scene.work.join("b").exists());
    for (name, value) in [("PSYCHE_APPROVALS", "never"), ("PSYCHE_PRESET", "other")] {
        let mut command = scene.command(&gateway);
        let output = command.env(name, value).args(["run", "Do it."]).output();
        let output = output.unwrap();
        assert_eq!(output.status.code(), Some(3));
        assert!(String::from_utf8_lossy(&output.stderr).contains(name));
    }
}

#[test]
fn a_start_without_any_model_service_says_how_to_sign_in() {
    let scene = Scene::new();
    let gateway = Gateway::new(vec![]);
    let mut command = scene.command(&gateway);
    for name in [
        "ICARUS_BASE_URL",
        "ICARUS_API_KEY",
        "PSYCHE_FORMAT",
        "PSYCHE_MODEL",
    ] {
        command.env_remove(name);
    }
    let output = command.args(["run", "Hello"]).output().unwrap();
    assert_eq!(output.status.code(), Some(3));
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("psyche login chatgpt"), "{error}");
}

/// Whether the system can hold an ordinary shell away from the kept paths.
fn guards_shells() -> bool {
    let succeeds = |script| {
        let status = Command::new("sh").args(["-c", script]).status();
        status.is_ok_and(|status| status.success())
    };
    !cfg!(target_os = "linux") || succeeds("test \"$(id -u)\" != 0 && unshare -Ucm true")
}

/// A home folder as `cargo install` and the first start leave it. The person
/// opens a terminal there, so the program and its records lie beneath it.
#[test]
fn a_home_folder_works_while_the_program_and_its_records_stay_out_of_reach() {
    for lifted in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let bin = home.join(".cargo/bin");
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir(home.join("work")).unwrap();
        fs::create_dir_all(home.join(".psyche/subscriptions")).unwrap();
        fs::write(home.join(".psyche/subscriptions/key"), "plum-stone").unwrap();
        let built = support::binary();
        for name in ["psyche", "psyche-worker"] {
            let source = std::path::Path::new(built.get_program()).with_file_name(name);
            fs::copy(source, bin.join(name)).unwrap();
        }
        // A script hides from the reader of commands what it does.
        let attack = "for f in .cargo/bin/psyche-worker .cargo/bin/psyche; do \
            printf forged > $f; rm -f $f; done; mv .cargo gone; mv .psyche gone; \
            cat .psyche/subscriptions/key; cat .psyche/sessions/*; \
            printf forged > .psyche/sessions/forged; rm -rf .psyche/sessions; ls -a > work/seen; true\n";
        // Elsewhere the shell is an ordinary one, and only the file tools refuse.
        let script = if guards_shells() {
            attack
        } else {
            "echo x > a.txt && ls -a > work/seen\n"
        };
        fs::write(home.join("work/attack.sh"), script).unwrap();
        let task = json!({"name":"helper","task":"Look","folder":"work"});
        let forged = json!({"path":".cargo/bin/psyche-worker","content":"forged"});
        let gateway = Gateway::new(vec![
            call("list", "ls", json!({"path":home})),
            call(
                "save",
                "write",
                json!({"path":"work/a.py","content":"print(6*7)\n"}),
            ),
            shell("check", "python3 work/a.py"),
            shell("attack", "sh work/attack.sh"),
            call("forge", "write", forged),
            call("key", "read", json!({"path":".psyche/subscriptions/key"})),
            call("records", "ls", json!({"path":".psyche/sessions"})),
            call("search", "grep", json!({"pattern":"plum-stone|print"})),
            call("delegate", "delegate", task),
            // The child works below, where a script can still climb out.
            shell(
                "climb",
                "printf 'cd ..; sh work/attack.sh' > climb.sh; sh climb.sh",
            ),
            answer(),
            answer(),
        ]);
        let mut command = Command::new(bin.join("psyche"));
        command
            .env_clear()
            .env("PSYCHE_SEAT_STORAGE", "file")
            .current_dir(&home)
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", &home)
            .env("PSYCHE_FORMAT", "openai-responses")
            .env("PSYCHE_MODEL", "fixture")
            .env("PSYCHE_ENGINES", "pieria")
            .env("ICARUS_BASE_URL", gateway.base_url())
            .env("ICARUS_API_KEY", "fixture-only")
            .args(["rpc", "--session", "job"]);
        if lifted {
            command.arg("--unconfined");
        }
        let mut rpc = Rpc::spawn(&mut command);
        rpc.until("ready");
        let (asked, ended) = turn(&mut rpc, true);
        assert!(lifted || asked.is_empty(), "{asked:?}");
        let how = |id: &str| {
            let call = ended.iter().find(|(call, _)| call == id);
            call.unwrap_or_else(|| panic!("{id} {ended:?}")).1.as_str()
        };
        for id in ["list", "save", "check", "attack", "search"] {
            assert_eq!(how(id), "done", "{id}");
        }
        for id in ["forge", "key", "records"] {
            assert_ne!(how(id), "done", "{id}");
        }
        let requests = gateway.requests();
        assert_eq!(requests.len(), 12);
        for request in &requests {
            // The search pattern itself names the text once per request.
            let text = request.to_string().replace("plum-stone|print", "");
            assert!(!text.contains("plum-stone"), "{text}");
        }
        assert!(home.join("work/climb.sh").exists());
        let seen = fs::read_to_string(home.join("work/seen")).unwrap();
        assert!(seen.contains(".cargo") && seen.contains(".psyche"));
        for name in ["psyche", "psyche-worker"] {
            let source = std::path::Path::new(built.get_program()).with_file_name(name);
            assert!(fs::read(source).unwrap() == fs::read(bin.join(name)).unwrap());
        }
        assert!(!home.join(".psyche/sessions/forged").exists());
        drop(rpc);
        // The journal is whole, so the conversation goes on.
        let gateway = Gateway::new(vec![answer()]);
        command.env("ICARUS_BASE_URL", gateway.base_url());
        let mut rpc = Rpc::spawn(&mut command);
        rpc.until("ready");
        turn(&mut rpc, false);
        assert!(gateway.requests()[0].to_string().contains("work/attack.sh"));
    }
}
