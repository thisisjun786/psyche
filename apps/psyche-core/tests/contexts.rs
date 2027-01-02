// SPDX-License-Identifier: AGPL-3.0-only
//! One agent that chats, researches and codes in the same conversation.
#[path = "stop_work/rpc.rs"]
#[allow(dead_code)]
mod rpc;
mod support;

use psys_kit::contexts::{Switch, switches};
use psys_session_journal::Sessions;
use psys_types::{Format, Owner};
use rpc::{Rpc, reply};
use serde_json::{Value, json};
use std::{fs, path::Path, process::Command};
use support::Gateway;

const CODE: &str = include_str!("../../../crates/packs/psys-pack-coding/kits/code/working.md");
const HANDOFF: &str = include_str!("../../../crates/packs/psys-pack-coding/kits/code/handoff.md");
const RESEARCH: &str =
    include_str!("../../../crates/packs/psys-pack-general/kits/research/working.md");

fn first(page: &str) -> &str {
    page.lines().find(|line| !line.starts_with('#')).unwrap()
}

fn answer() -> String {
    reply(Format::Responses, None)
}

fn call(id: &str, tool: &str, args: Value) -> String {
    reply(Format::Responses, Some((id, tool, args)))
}

fn work() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join("work")).unwrap();
    root
}

fn command(root: &Path, gateway: &Gateway) -> Command {
    let mut command = support::binary();
    command
        .current_dir(root.join("work"))
        .env("PSYCHE_HOME", root.join("home"))
        .env("PSYCHE_ENGINES", "pieria")
        .env("PSYCHE_FORMAT", "openai-responses")
        .env("PSYCHE_APPROVALS", "workspace")
        .env("ICARUS_BASE_URL", gateway.base_url())
        .env("ICARUS_API_KEY", "fixture-only")
        .args(["rpc", "--session", "parent", "--model", "fixture"]);
    command
}

fn open(command: &mut Command) -> Rpc {
    let rpc = Rpc::spawn(command);
    rpc.until("ready");
    rpc
}

/// Say something and wait for the answer. A permission question fails here.
fn say(rpc: &mut Rpc, id: u64, text: &str) {
    rpc.send(json!({"type":"prompt","id":id,"text":text}));
    rpc.until("accepted");
    rpc.until("done");
}

fn product(root: &Path, agent: &str) -> std::path::PathBuf {
    let folder = root.join("product");
    fs::create_dir_all(folder.join("agents")).unwrap();
    fs::write(
        folder.join("product.yaml"),
        "format: unstable-1\nname: Harbor\nmade_for: 0.0.1-alpha.1\npacks: [coding, general]\n",
    )
    .unwrap();
    fs::write(folder.join("agents/mara.yaml"), agent).unwrap();
    folder
}

fn tool<'a>(request: &'a Value, name: &str) -> Option<&'a Value> {
    let tools = request["tools"].as_array().unwrap();
    tools.iter().find(|tool| tool["name"] == name)
}

/// The front of each request stays byte for byte and only its end grows.
fn assert_append_only(requests: &[Value]) {
    for pair in requests.windows(2) {
        for part in ["instructions", "tools"] {
            assert_eq!(pair[0][part].to_string(), pair[1][part].to_string());
        }
        let items = |request: &Value| -> Vec<String> {
            let input = request["input"].as_array().unwrap();
            input.iter().map(Value::to_string).collect()
        };
        let (before, after) = (items(&pair[0]), items(&pair[1]));
        assert!(after.starts_with(&before), "{before:#?}\n{after:#?}");
    }
}

fn recorded(root: &Path) -> Vec<Switch> {
    let db = Sessions::at(root.join("home/sessions"));
    let owner = Owner::new("psyche", "local", "core").unwrap();
    let list = db.list(&owner).unwrap();
    let key = &list.iter().find(|s| s.key.name == "parent").unwrap().key;
    switches(&db.entries(key).unwrap(), key)
}

#[test]
fn chat_research_and_code_share_one_conversation_without_getting_in_each_others_way() {
    let root = work();
    fs::write(root.path().join("work/main.py"), "print('tide')\n").unwrap();
    let edit = json!({"path":"main.py","edits":[{"oldText":"'tide'","newText":"'ebb'"}]});
    let gateway = Gateway::new(vec![
        answer(),
        call("r", "use_kit", json!({"kit":"research"})),
        // Any tool works, whichever kit is open.
        call("w", "write", json!({"path":"report.md","content":"Tides"})),
        answer(),
        call("c", "use_kit", json!({"kit":"code"})),
        call("e", "edit", edit),
        answer(),
        answer(),
    ]);
    let mut rpc = open(&mut command(root.path(), &gateway));
    say(&mut rpc, 1, "What should I cook tonight?");
    // The first answer took one call. Nothing sorted the message before it.
    assert_eq!(gateway.requests().len(), 1);
    say(&mut rpc, 2, "Write me a report on tides.");
    say(&mut rpc, 3, "Now fix main.py.");
    rpc.finish(0);
    // A reopened conversation keeps the same front too.
    let mut rpc = open(&mut command(root.path(), &gateway));
    say(&mut rpc, 1, "Back to dinner. Rice or noodles?");
    rpc.finish(0);
    let changed = fs::read_to_string(root.path().join("work/main.py")).unwrap();
    assert_eq!(changed, "print('ebb')\n");
    assert!(root.path().join("work/report.md").exists());

    let requests = gateway.requests();
    assert_eq!(requests.len(), 8);
    assert_append_only(&requests);
    let count = |at: usize, page: &str| requests[at].to_string().matches(first(page)).count();
    // Each text arrives with its own task, once, and chat never brings any.
    let research: Vec<_> = (0..8).map(|at| count(at, RESEARCH)).collect();
    let code: Vec<_> = (0..8).map(|at| count(at, CODE)).collect();
    assert_eq!(research, [0, 0, 1, 1, 1, 1, 1, 1]);
    assert_eq!(code, [0, 0, 0, 0, 0, 1, 1, 1]);
    let input = |at: usize| requests[at]["input"].as_array().unwrap();
    let back = json!(input(7)[input(6).len()..]).to_string();
    assert!(
        back.contains("Rice or noodles?") && !back.contains("Kit "),
        "{back}"
    );
    // The page that only a dedicated run needs never enters the conversation.
    assert!((0..8).all(|at| count(at, HANDOFF) == 0));

    let contents = tool(&requests[0], "use_kit").unwrap();
    assert_eq!(
        contents["parameters"]["properties"]["kit"]["enum"],
        json!(["code", "research"])
    );
    assert!(contents.to_string().len() < 600, "{contents}");

    let found = recorded(root.path());
    let read: Vec<_> = found
        .iter()
        .map(|s| {
            let text = |said: &Option<psys_kit::contexts::Said>| {
                said.as_ref().map(|said| said.text.clone()).unwrap()
            };
            (s.kit.as_str(), text(&s.before), text(&s.after))
        })
        .collect();
    let told = |kit, before: &str, after: &str| (kit, before.to_owned(), after.to_owned());
    assert_eq!(
        read,
        [
            told(
                "research",
                "Write me a report on tides.",
                "Now fix main.py."
            ),
            told(
                "code",
                "Now fix main.py.",
                "Back to dinner. Rice or noodles?"
            ),
        ]
    );
}

#[test]
fn an_unknown_kit_never_stops_the_task() {
    let root = work();
    let gateway = Gateway::new(vec![
        call("one", "use_kit", json!({"kit":"poetry"})),
        answer(),
    ]);
    let mut rpc = open(&mut command(root.path(), &gateway));
    say(&mut rpc, 1, "Write a poem.");
    rpc.finish(0);
    let result = gateway.requests()[1]["input"].to_string();
    assert!(result.contains("Go on without one, or use code, research."));
    assert_eq!(recorded(root.path()), []);
}

#[test]
fn an_agent_with_one_kind_of_work_carries_no_table_of_contents() {
    let root = work();
    // The bundled coding agent declares no kits.
    let gateway = Gateway::new(vec![answer()]);
    let mut rpc = open(
        command(root.path(), &gateway)
            .env("PSYCHE_PRESET", "coding")
            .env_remove("PSYCHE_APPROVALS"),
    );
    say(&mut rpc, 1, "Hello.");
    rpc.finish(0);
    let request = &gateway.requests()[0];
    let words = request["tools"].to_string() + &request["instructions"].to_string();
    assert!(!words.contains("use_kit") && !words.contains("\"kit\""));
    let delegate = tool(request, "delegate").unwrap()["parameters"]["properties"].clone();
    let full: Value = serde_json::from_str(&psys_runtime::delegate_tool().schema.0).unwrap();
    let names = |all: &Value| all.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    assert_eq!(names(&delegate), names(&full["properties"]));

    // An agent that works with a single kit opens with its text.
    let root = work();
    let folder = product(root.path(), "name: Mara\nconduct: work\nkits: [code]\n");
    let gateway = Gateway::new(vec![answer()]);
    let mut rpc = open(command(root.path(), &gateway).env("PSYCHE_PRODUCT", folder));
    say(&mut rpc, 1, "Hello.");
    rpc.finish(0);
    let request = &gateway.requests()[0];
    assert!(tool(request, "use_kit").is_none());
    assert!(!request["tools"].to_string().contains("\"kit\""));
    let fixed = request["instructions"].as_str().unwrap();
    assert_eq!(fixed.matches(first(CODE)).count(), 1, "{fixed}");

    // The text does not depend on the engine that writes the character, and
    // the person's own addition still follows it and matches on reopening.
    let root = work();
    let folder = product(root.path(), "name: Mara\nconduct: work\nkits: [code]\n");
    let gateway = Gateway::new(vec![answer(), answer()]);
    for id in [1, 2] {
        let mut command = command(root.path(), &gateway);
        command
            .env("PSYCHE_PRODUCT", &folder)
            .env("PSYCHE_ENGINES", "none")
            .args(["--append-instructions", "Use tabs."]);
        let mut rpc = open(&mut command);
        say(&mut rpc, id, "Hello.");
        rpc.finish(0);
    }
    let requests = gateway.requests();
    let fixed = requests[0]["instructions"].as_str().unwrap();
    assert!(
        fixed.contains(CODE.trim()) && fixed.contains("published change.\nUse tabs.\n"),
        "{fixed}"
    );
    assert_append_only(&requests);
}

#[test]
fn a_products_own_kit_opens_and_respects_the_agents_tools() {
    let root = work();
    let folder = product(
        root.path(),
        "name: Mara\ntools: [read]\nkits:\n  - code\n  - {kind: menu, about: Plan the week's meals, instructions: Ask about allergies first.}\n",
    );
    let gateway = Gateway::new(vec![call("m", "use_kit", json!({"kit":"menu"})), answer()]);
    let mut rpc = open(command(root.path(), &gateway).env("PSYCHE_PRODUCT", folder));
    say(&mut rpc, 1, "Plan our dinners.");
    rpc.finish(0);
    let requests = gateway.requests();
    // `code` needs tools that this agent was not given, so it is not offered.
    let kinds = &tool(&requests[0], "use_kit").unwrap()["parameters"]["properties"]["kit"]["enum"];
    assert_eq!(kinds, &json!(["menu"]));
    assert!(
        requests[1]["input"]
            .to_string()
            .contains("Ask about allergies first.")
    );
}

#[test]
fn a_kit_that_cannot_work_stops_the_start_and_is_named() {
    for (kits, named) in [
        ("[code, cdoe]", "agent mara: unknown kit \"cdoe\""),
        (
            "[browser]",
            "agent mara: kit \"browser\" needs the unknown tool \"browser\"",
        ),
        (
            "[{kind: menu, about: Meals, instructions: Ask., tools: [reed]}]",
            "unknown tool \"reed\" in kits.tools",
        ),
        (
            "[{kind: menu, about: Meals, instructions: Ask., effort: hihg}]",
            "unknown kit effort \"hihg\"",
        ),
    ] {
        let root = work();
        // The selected agent is fine. The other one of the product is not.
        let folder = product(root.path(), &format!("name: Mara\nkits: {kits}\n"));
        fs::write(folder.join("agents/anna.yaml"), "name: Anna\n").unwrap();
        let gateway = Gateway::new(vec![]);
        let output = command(root.path(), &gateway)
            .env("PSYCHE_PRODUCT", folder)
            .env("PSYCHE_AGENT", "anna")
            .output()
            .unwrap();
        assert!(!output.status.success());
        let told = String::from_utf8_lossy(&output.stdout).into_owned()
            + &String::from_utf8_lossy(&output.stderr);
        let told = told.replace("\\\"", "\"");
        assert!(told.contains(named), "{told}");
    }
}

#[test]
fn large_work_runs_with_the_whole_kit_and_leaves_the_conversation_alone() {
    let root = work();
    let task = json!({"name":"port","task":"Port the parser.","kit":"code"});
    let light = json!({"name":"look","task":"Look around.","kit":"code",
        "mode":"read_only","effort":"low"});
    let gateway = Gateway::new(vec![
        answer(),
        call("d", "delegate", task),
        answer(),
        call("l", "delegate", light),
        answer(),
        answer(),
        answer(),
    ]);
    let mut rpc = open(&mut command(root.path(), &gateway));
    say(&mut rpc, 1, "Good morning.");
    say(&mut rpc, 2, "Port the whole parser, please.");
    say(&mut rpc, 3, "Thanks. Tea or coffee?");
    rpc.finish(0);

    let requests = gateway.requests();
    assert_eq!(requests.len(), 7);
    let kit = tool(&requests[0], "delegate").unwrap()["parameters"]["properties"]["kit"].clone();
    assert_eq!(kit["enum"], json!(["code", "research"]));

    let child = &requests[2];
    let fixed = child["instructions"].as_str().unwrap();
    for page in [CODE, HANDOFF] {
        assert!(fixed.contains(page.trim()), "{fixed}");
    }
    assert!(!fixed.contains("Moirai"), "{fixed}");
    let names = |request: &Value| -> Vec<String> {
        let tools = request["tools"].as_array().unwrap();
        tools
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_owned())
            .collect()
    };
    for name in ["read", "edit", "write", "shell", "grep"] {
        assert!(names(child).iter().any(|n| n == name), "{name}");
    }
    assert!(
        !names(child)
            .iter()
            .any(|n| n == "delegate" || n == "use_kit")
    );
    // The kit asks for more thought than chat. The call can still say less.
    assert_eq!(child["reasoning"]["effort"], "high");
    assert_eq!(requests[4]["reasoning"]["effort"], "low");
    assert!(
        !names(&requests[4])
            .iter()
            .any(|n| n == "edit" || n == "shell")
    );

    let parent: Vec<_> = [0, 1, 3, 5, 6].map(|at| requests[at].clone()).into();
    assert_append_only(&parent);
    for request in &parent {
        assert!(!request.to_string().contains(first(CODE)));
    }
}

#[test]
fn a_pack_that_is_unknown_or_left_out_stops_the_start_and_is_named() {
    for (packs, named) in [
        (
            "packs: [codding]",
            "unknown pack \"codding\" in product.yaml. This core has these packs: coding, general",
        ),
        (
            "packs: [general]",
            "agent mara: the kit \"code\" is in the pack \"coding\". Add coding to packs",
        ),
        (
            "",
            "agent mara: the kit \"code\" is in the pack \"coding\". Add coding to packs",
        ),
    ] {
        let root = work();
        let folder = product(root.path(), "name: Mara\nkits: [code]\n");
        let head = "format: unstable-1\nname: Harbor\nmade_for: 0.0.1-alpha.1\n";
        fs::write(folder.join("product.yaml"), format!("{head}{packs}\n")).unwrap();
        let gateway = Gateway::new(vec![]);
        let output = command(root.path(), &gateway)
            .env("PSYCHE_PRODUCT", folder)
            .output()
            .unwrap();
        assert!(!output.status.success());
        let told = String::from_utf8_lossy(&output.stdout).into_owned()
            + &String::from_utf8_lossy(&output.stderr);
        let told = told.replace("\\\"", "\"");
        assert!(told.contains(named), "{told}");
    }
}

#[test]
fn an_open_kit_changes_no_tool_and_answers_no_approval() {
    let root = work();
    let path = root.path().join("outside.md").display().to_string();
    let write = |id: &str| call(id, "write", json!({"path":&path,"content":"Tides"}));
    let gateway = Gateway::new(vec![
        write("before"),
        answer(),
        call("open", "use_kit", json!({"kit":"code"})),
        write("after"),
        answer(),
    ]);
    let mut rpc = open(command(root.path(), &gateway).env("PSYCHE_APPROVALS", "every"));
    for (id, text) in [(1, "Save the tides."), (2, "Now as a coding task.")] {
        rpc.send(json!({"type":"prompt","id":id,"text":text}));
        let run = rpc.until("accepted")["run"].clone();
        // The same write asks the same question, with the kit open or not.
        let asked = rpc.until("permission");
        rpc.send(
            json!({"type":"decision","id":id + 10,"run":run,"act":asked["act"],
            "revision":asked["revision"],"permission":asked["permission"],"allow":false}),
        );
        rpc.until("decision");
        rpc.until("done");
    }
    rpc.finish(0);
    assert!(!root.path().join("outside.md").exists());
    assert_append_only(&gateway.requests());
}

/// The definitions that most conversations never use open as outlines. Reading
/// one in full adds a result, so the front of every request keeps its bytes, also
/// after the session is opened again.
#[test]
fn a_rare_tool_is_read_in_full_on_demand_without_touching_the_cached_front() {
    let root = work();
    let gateway = Gateway::new(vec![
        answer(),
        call("h", "tool_help", json!({"name":"delete_messages"})),
        call("f", "delete_messages", json!({"find":"walnut"})),
        answer(),
        // An outline is enough to call a tool.
        call(
            "l",
            "work_list",
            json!({"items":[{"text":"Water the fern","done":true}]}),
        ),
        answer(),
        answer(),
    ]);
    let start = || {
        let mut command = command(root.path(), &gateway);
        command.env("PSYCHE_ENGINES", "none");
        open(&mut command)
    };
    let mut rpc = start();
    say(&mut rpc, 1, "My safe word is walnut.");
    say(&mut rpc, 2, "Where did I say walnut?");
    say(&mut rpc, 3, "Water the fern.");
    rpc.finish(0);
    let mut rpc = start();
    say(&mut rpc, 1, "Thanks.");
    rpc.finish(0);

    let requests = gateway.requests();
    assert_eq!(requests.len(), 7);
    assert_append_only(&requests);
    let full = psys_kit::look_back::delete::tool();
    let front = requests[0]["tools"].to_string();
    assert!(!front.contains("Judge by meaning"));
    let output =
        |at: usize| requests[at]["input"].as_array().unwrap().last().unwrap()["output"].to_string();
    assert!(output(2).contains(&full.about), "{}", output(2));
    assert!(output(3).contains("walnut"), "{}", output(3));
    assert!(output(5).contains("1 done, 0 open"), "{}", output(5));

    // What the same opening weighs with every definition in full.
    let weigh = |tool: &Value| tool.to_string().len();
    let size = |name: &str| weigh(tool(&requests[0], name).unwrap());
    let mut all = psys_kit::hands::workspace_tools();
    all.extend([
        full,
        psys_kit::work_list::tool(),
        psys_kit::look_back::tool(),
        psys_kit::provider_auth::tool(),
        psys_kit::scenario::tool(),
    ]);
    let (mut before, mut after) = (0, size("tool_help"));
    for name in [
        "delegate",
        "delete_messages",
        "look_back",
        "provider_auth",
        "scenario",
        "work_list",
    ] {
        let tool = all.iter().find(|tool| tool.name == name).unwrap();
        let schema: Value = serde_json::from_str(&tool.schema.0).unwrap();
        before += weigh(
            &json!({"type":"function","name":name,"description":tool.about,
            "strict":false,"parameters":schema}),
        );
        after += size(name);
    }
    println!(
        "rare tools: {before} bytes before, {after} after, all tools {}",
        front.len()
    );
    assert!(after * 10 < before * 7, "{before} to {after}");
    // The tools of ordinary work lose nothing.
    for name in ["read", "edit", "shell", "task_output"] {
        let whole = all.iter().find(|tool| tool.name == name).unwrap();
        assert_eq!(
            tool(&requests[0], name).unwrap()["description"],
            whole.about
        );
    }
}
