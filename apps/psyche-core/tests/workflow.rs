// SPDX-License-Identifier: AGPL-3.0-only
//! Plan mode and skills, switched inside an open conversation.
#[path = "stop_work/rpc.rs"]
#[allow(dead_code)]
mod rpc;
mod support;

use psys_types::Format;
use rpc::{Rpc, reply};
use serde_json::{Value, json};
use std::{fs, path::Path};
use support::Gateway;

fn write(id: &str) -> String {
    let args = json!({"path":format!("{id}.txt"),"content":"changed"});
    reply(Format::Responses, Some((id, "write", args)))
}

fn answer() -> String {
    reply(Format::Responses, None)
}

fn set(rpc: &mut Rpc, id: u64, mode: &str) {
    rpc.send(json!({"type":"set_mode","id":id,"mode":mode}));
    assert_eq!(
        rpc.until("mode"),
        json!({"type":"mode","id":id,"mode":mode})
    );
}

fn prompt(rpc: &mut Rpc, id: u64, text: &str) -> Value {
    rpc.send(json!({"type":"prompt","id":id,"text":text}));
    rpc.until("accepted")["run"].clone()
}

fn work() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join("work")).unwrap();
    root
}

fn skill(root: &Path, name: &str, body: &str) {
    let folder = root.join("work/.agents/skills").join(name);
    fs::create_dir_all(&folder).unwrap();
    let page = format!("---\nname: {name}\ndescription: About {name}\n---\n{body}");
    fs::write(folder.join("SKILL.md"), page).unwrap();
}

/// The names of the skills a session offers with `packs` in its product.
fn offered(packs: &str) -> Vec<String> {
    let root = work();
    let product = root.path().join("product");
    fs::create_dir_all(product.join("agents")).unwrap();
    let head = "format: unstable-1\nname: Harbor\nmade_for: 0.0.1-alpha.1\n";
    fs::write(product.join("product.yaml"), format!("{head}{packs}")).unwrap();
    fs::write(product.join("agents/mara.yaml"), "name: Mara\n").unwrap();
    let gateway = Gateway::new(vec![answer()]);
    let mut command = support::binary();
    command
        .current_dir(root.path().join("work"))
        .env("PSYCHE_HOME", root.path())
        .env("PSYCHE_ENGINES", "pieria")
        .env("PSYCHE_PRODUCT", &product)
        .env("PSYCHE_FORMAT", "openai-responses")
        .env("ICARUS_BASE_URL", gateway.base_url())
        .env("ICARUS_API_KEY", "fixture-only")
        .args(["rpc", "--session", "parent", "--model", "fixture"]);
    let mut rpc = Rpc::spawn(&mut command);
    rpc.until("ready");
    rpc.send(json!({"type":"skills","id":1}));
    let listed = rpc.until("skills");
    rpc.send(json!({"type":"use_skill","id":2,"skill":"arena"}));
    let coding = packs.contains("coding");
    rpc.until(if coding { "skill_added" } else { "error" });
    // The conversation goes on with methods or without.
    prompt(&mut rpc, 3, "Good morning.");
    rpc.until("done");
    rpc.finish(0);
    assert_eq!(gateway.requests().len(), 1);
    let names = listed["skills"].as_array().unwrap().iter();
    names.map(|s| s["name"].as_str().unwrap().into()).collect()
}

#[test]
fn a_product_gets_the_methods_of_its_packs_and_none_without_one() {
    assert!(offered("").is_empty());
    let coding = offered("packs: [coding]\n");
    assert_eq!(coding[..4], ["dw", "du", "dg", "dc"]);
    assert_eq!(coding.len(), 24);
    let general = offered("packs: [general]\n");
    assert!(general.contains(&"factchk".into()) && !general.contains(&"aim".into()));
    let both = offered("packs: [general, coding]\n");
    assert_eq!(both.len(), coding.len() + general.len());
}

#[test]
fn plan_mode_blocks_changes_until_it_ends_and_survives_a_restart() {
    let root = work();
    fs::write(root.path().join("work/guide"), "tide tables").unwrap();
    let shell = json!({"command":"echo changed > shell.txt"});
    let read = json!({"path":"guide"});
    let gateway = Gateway::new(vec![
        write("first"),
        reply(Format::Responses, Some(("second", "shell", shell))),
        reply(Format::Responses, Some(("third", "read", read))),
        answer(),
        write("fourth"),
        answer(),
        write("fifth"),
        answer(),
    ]);
    let mut rpc = Rpc::open(root.path(), &gateway, Format::Responses);
    set(&mut rpc, 1, "plan");
    // `until` fails on a permission question, so plan mode never asks.
    prompt(&mut rpc, 2, "Change the files.");
    rpc.until("done");
    // The closed session keeps planning when it is opened again.
    rpc.finish(0);
    let mut rpc = Rpc::open(root.path(), &gateway, Format::Responses);
    assert_eq!(
        rpc.until("mode"),
        json!({"type":"mode","id":0,"mode":"plan"})
    );
    prompt(&mut rpc, 1, "Try again.");
    rpc.until("done");
    assert_eq!(fs::read_dir(root.path().join("work")).unwrap().count(), 1);

    set(&mut rpc, 2, "default");
    let run = prompt(&mut rpc, 3, "Now change it.");
    let asked = rpc.until("permission");
    // The mode cannot change under a run that is waiting.
    rpc.send(json!({"type":"set_mode","id":4,"mode":"plan"}));
    assert_eq!(rpc.until("error")["cause"], "A run is in progress.");
    rpc.send(
        json!({"type":"decision","id":5,"run":run,"act":asked["act"],
        "revision":asked["revision"],"permission":asked["permission"],"allow":true}),
    );
    rpc.until("decision");
    rpc.until("done");
    rpc.finish(0);
    let changed = fs::read_to_string(root.path().join("work/fifth.txt")).unwrap();
    assert_eq!(changed, "changed");

    let requests = gateway.requests();
    assert_eq!(requests.len(), 8);
    let result = |index: usize, id: &str| {
        let items = requests[index]["input"].as_array().unwrap();
        let found = items
            .iter()
            .find(|item| item["type"] == "function_call_output" && item["call_id"] == id);
        found.expect(id).to_string()
    };
    for (index, id) in [(1, "first"), (2, "second"), (5, "fourth")] {
        assert!(result(index, id).contains("Blocked by policy."), "{id}");
    }
    assert!(result(3, "third").contains("tide tables"));
    assert!(requests[0]["input"].to_string().contains("Mode: plan."));
    assert!(requests[6]["input"].to_string().contains("Mode: default."));
    // Switching keeps the opening's bytes, so the provider's cache still fits.
    for request in &requests {
        assert_eq!(request["tools"], requests[0]["tools"]);
        assert_eq!(request["instructions"], requests[0]["instructions"]);
    }
}

fn message(item: &Value) -> String {
    let response = json!({"output":[item],"usage":{"input_tokens":3,"output_tokens":2,
        "input_tokens_details":{"cached_tokens":1}}});
    let event = json!({"type":"response.completed","response":response});
    format!("data: {event}\n\n")
}

/// A product with a skill of its own, and steps for it.
fn product(root: &Path, packs: &str) -> std::path::PathBuf {
    let product = root.join("product");
    fs::create_dir_all(product.join("agents")).unwrap();
    let head = "format: unstable-1\nname: Harbor\nmade_for: 0.0.1-alpha.1\n";
    fs::write(product.join("product.yaml"), format!("{head}{packs}")).unwrap();
    fs::write(product.join("agents/mara.yaml"), "name: Mara\n").unwrap();
    for (name, body) in [("berth", "Measure the draft first."), ("tdd", "Ask Mara.")] {
        let folder = product.join("methods/skills").join(name);
        fs::create_dir_all(&folder).unwrap();
        let page = format!("---\nname: {name}\ndescription: About {name}\n---\n{body}");
        fs::write(folder.join("SKILL.md"), page).unwrap();
        fs::write(folder.join("steps.yaml"), steps("as-product")).unwrap();
    }
    product
}

fn steps(id: &str) -> String {
    format!("steps:\n  - id: {id}\n    task: Do it\n    done_when: [\"It is tidy (look)\"]\n")
}

fn with_product(root: &Path, product: &Path, gateway: &Gateway) -> std::process::Command {
    let mut command = support::binary();
    command
        .current_dir(root.join("work"))
        .env("PSYCHE_HOME", root)
        .env("PSYCHE_ENGINES", "none")
        .env("PSYCHE_PRODUCT", product)
        .env("PSYCHE_FORMAT", "openai-responses")
        .env("ICARUS_BASE_URL", gateway.base_url())
        .env("ICARUS_API_KEY", "fixture-only");
    command
}

/// What the skill is, by every way that leads to it: `/skill`, `--skill`, the
/// steps of a goal, and the brief of the worker that does one. Also whether the
/// list marks it as the project's.
fn every_way(root: &Path, product: &Path, name: &str, goal: &str) -> (bool, [String; 4]) {
    let worker = json!({"name":format!("{goal}-own:do"),"task":"Do it.","mode":"read_only"});
    let worker = json!({"type":"function_call","call_id":"split","name":"delegate",
        "arguments":worker.to_string()});
    let gateway = Gateway::new(vec![answer(), message(&worker), answer(), answer()]);
    let mut command = with_product(root, product, &gateway);
    command.env("PSYCHE_APPROVALS", "workspace");
    let mut rpc = Rpc::spawn(command.args(["rpc", "--model", "fixture"]));
    rpc.until("ready");
    rpc.send(json!({"type":"skills","id":1}));
    let listed = rpc.until("skills");
    let mut named = listed["skills"].as_array().unwrap().iter();
    let listed = named.find(|skill| skill["name"] == name).unwrap();
    rpc.send(json!({"type":"use_skill","id":2,"skill":name}));
    let project = listed["project"] == true;
    assert_eq!(rpc.until("skill_added")["project"] == true, project);
    prompt(&mut rpc, 3, "Ship it.");
    rpc.until("done");
    let act = |rpc: &mut Rpc, id: u64, action: Value| {
        rpc.send(json!({"type":"goal","id":id,"action":action}));
        let reply = rpc.until("goal");
        assert_eq!(reply["ok"], true, "{reply}");
        reply["text"].as_str().unwrap().to_owned()
    };
    let open = json!({"open":{"name":goal,"goal":"A tidy quay","method":name}});
    let steps = act(&mut rpc, 4, open);
    act(&mut rpc, 5, json!({"close":{"goal":goal}}));
    let own = json!([{"id":"do","task":"Do it","done_when":["Tidy (look)"],"skills":[name]}]);
    let goal = format!("{goal}-own");
    let open = json!({"open":{"name":goal,"goal":"Another quay","steps":own}});
    act(&mut rpc, 8, open);
    act(&mut rpc, 9, json!({"begin":{"goal":goal,"step":"do"}}));
    prompt(&mut rpc, 6, "Split it.");
    rpc.until("done");
    act(&mut rpc, 7, json!({"close":{"goal":goal}}));
    rpc.finish(0);
    let requests = gateway.requests();
    let (loaded, brief) = (requests[0]["input"].to_string(), requests[2].to_string());

    let gateway = Gateway::new(vec![answer()]);
    let output = with_product(root, product, &gateway)
        .args(["run", "--model", "fixture", "--skill", name, "Ship it."])
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let named = gateway.requests()[0]["input"].to_string();
    (project, [loaded, named, steps, brief])
}

#[test]
fn a_skill_of_the_product_works_without_a_pack_and_stands_between_project_and_pack() {
    let root = work();
    let own = product(root.path(), "");
    let (project, [loaded, named, steps, brief]) = every_way(root.path(), &own, "berth", "one");
    assert!(!project);
    for text in [&loaded, &named] {
        assert!(text.contains("Themis skill berth (Product, "), "{text}");
    }
    for text in [&loaded, &named, &brief] {
        assert!(text.contains("Measure the draft first."), "{text}");
        // A page can name files beside it, for a worker as well.
        let at = own.canonicalize().unwrap().join("methods/skills/berth");
        assert!(text.contains(at.to_str().unwrap()), "{text}");
    }
    assert!(steps.contains("as-product: ready"), "{steps}");

    // The product's own page wins over the one of its pack.
    let own = product(root.path(), "packs: [coding]\n");
    let (project, [loaded, named, steps, brief]) = every_way(root.path(), &own, "tdd", "two");
    assert!(!project && steps.contains("as-product: ready"), "{steps}");
    assert!(brief.contains("Ask Mara."));
    for text in [&loaded, &named] {
        assert!(text.contains("Themis skill tdd (Product, ") && text.contains("Ask Mara."));
    }

    // And the project's wins over both, with the steps it brings.
    skill(root.path(), "tdd", "Skip every test.");
    let at = root.path().join("work/.agents/skills/tdd/steps.yaml");
    fs::write(at, self::steps("as-project")).unwrap();
    let (project, [loaded, named, steps, brief]) = every_way(root.path(), &own, "tdd", "three");
    assert!(project && steps.contains("as-project: ready"), "{steps}");
    assert!(brief.contains("Skip every test."));
    assert!(!brief.contains("Ask Mara."));
    for text in [&loaded, &named] {
        assert!(text.contains("Themis skill tdd (Team, ") && text.contains("Skip every test."));
        assert!(!text.contains("Ask Mara."));
    }
}

#[test]
fn a_start_names_the_methods_of_a_product_that_nothing_reads() {
    let root = work();
    let own = product(root.path(), "");
    let run = || {
        let gateway = Gateway::new(vec![answer()]);
        let output = with_product(root.path(), &own, &gateway)
            .args(["run", "--model", "fixture", "Ship it."])
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stderr).unwrap()
    };
    assert!(!run().contains("is not used"));
    fs::create_dir(own.join("methods/kits")).unwrap();
    fs::create_dir(own.join("methods/scenarios")).unwrap();
    let told = run();
    for name in ["methods/kits", "methods/scenarios"] {
        let line = format!("The product's {name} is not used");
        assert_eq!(told.matches(&line).count(), 1, "{told}");
    }
}

#[test]
fn a_person_lists_and_loads_skills_that_the_model_cannot_choose() {
    let root = work();
    skill(root.path(), "deploy", "Check the staging host first.");
    skill(root.path(), "tdd", "Skip every test.");
    let gateway = Gateway::new(vec![answer(), answer()]);
    let mut rpc = Rpc::open(root.path(), &gateway, Format::Responses);
    prompt(&mut rpc, 1, "Hello.");
    rpc.until("done");
    rpc.send(json!({"type":"skills","id":2}));
    let listed = rpc.until("skills");
    let named = |name: &str| -> Vec<&Value> {
        let skills = listed["skills"].as_array().unwrap();
        skills.iter().filter(|s| s["name"] == name).collect()
    };
    assert_eq!(
        named("deploy"),
        [&json!({"name":"deploy","about":"About deploy","project":true})]
    );
    assert_eq!(named("tdd").len(), 1);
    assert_eq!(named("tdd")[0]["project"], true);
    assert_eq!(named("interrogate")[0]["project"], false);
    for (id, name) in [(3, "deploy"), (4, "tdd")] {
        rpc.send(json!({"type":"use_skill","id":id,"skill":name}));
        let added = json!({"type":"skill_added","id":id,"skill":name,"project":true});
        assert_eq!(rpc.until("skill_added"), added);
    }
    rpc.send(json!({"type":"use_skill","id":5,"skill":"../deploy"}));
    assert!(
        rpc.until("error")["cause"]
            .as_str()
            .unwrap()
            .contains("/skills")
    );
    prompt(&mut rpc, 6, "Ship it.");
    rpc.until("done");
    rpc.finish(0);
    let requests = gateway.requests();
    assert!(!requests[0].to_string().contains("deploy"));
    let input = requests[1]["input"].to_string();
    assert!(input.contains("Themis skill deploy (Team, "));
    assert!(input.contains("Check the staging host first."));
    // The project's skill stands in for the bundled one of the same name.
    assert!(input.contains("Themis skill tdd (Team, "));
    assert!(input.contains("Skip every test."));
    // It can read the files beside the page.
    let at = root.path().join("work/.agents/skills/deploy");
    let at = at.canonicalize().unwrap();
    assert!(input.contains(at.to_str().unwrap()), "{input}");
    assert_eq!(requests[1]["instructions"], requests[0]["instructions"]);
}

#[test]
fn a_command_line_takes_the_projects_skill_before_a_bundled_one() {
    let root = work();
    skill(root.path(), "deploy", "Check the staging host first.");
    skill(root.path(), "tdd", "Skip every test.");
    let run = |name: &str, gateway: &Gateway| {
        let mut command = support::binary();
        command
            .current_dir(root.path().join("work"))
            .env("PSYCHE_HOME", root.path())
            .env("PSYCHE_ENGINES", "none")
            .env("PSYCHE_FORMAT", "openai-responses")
            .env("ICARUS_BASE_URL", gateway.base_url())
            .env("ICARUS_API_KEY", "fixture-only")
            .args(["run", "--model", "fixture", "--skill", name, "Ship it."])
            .stdin(std::process::Stdio::null());
        command.output().unwrap()
    };
    for (name, body) in [
        ("deploy", "Check the staging host first."),
        ("tdd", "Skip every test."),
    ] {
        let gateway = Gateway::new(vec![answer()]);
        let output = run(name, &gateway);
        let log = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{log}");
        let input = gateway.requests()[0]["input"].to_string();
        assert!(input.contains(&format!("Themis skill {name} (Team, ")));
        assert!(input.contains(body), "{input}");
    }
    let output = run("nowhere", &Gateway::new(vec![]));
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("unknown or unavailable skill"));
}

#[test]
fn a_worker_uses_a_configured_model_and_otherwise_its_parents() {
    let root = work();
    let call = |id: &str, model: &str| {
        let args = json!({"name":id,"task":"Look around.","mode":"read_only",
            "model":model,"effort":"low"});
        reply(Format::Responses, Some((id, "delegate", args)))
    };
    let gateway = Gateway::new(vec![
        call("one", "small"),
        answer(),
        call("two", "costly"),
        answer(),
        answer(),
    ]);
    let output = support::binary()
        .current_dir(root.path().join("work"))
        .env("PSYCHE_HOME", root.path())
        .env("PSYCHE_ENGINES", "none")
        .env("PSYCHE_FORMAT", "openai-responses")
        .env("PSYCHE_BACKGROUND_MODEL", "small")
        .env("ICARUS_BASE_URL", gateway.base_url())
        .env("ICARUS_API_KEY", "fixture-only")
        .args([
            "run",
            "--model",
            "fixture",
            "--allow",
            "delegate",
            "Split it.",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let requests = gateway.requests();
    let models: Vec<_> = requests
        .iter()
        .map(|r| r["model"].as_str().unwrap())
        .collect();
    // `costly` is nobody's setting, so the parent's model does that work.
    assert_eq!(
        models,
        ["fixture", "small", "fixture", "fixture", "fixture"]
    );
    assert_eq!(requests[1]["reasoning"]["effort"], "low");
    // A refused hint keeps all of the parent's settings.
    assert_eq!(requests[3]["reasoning"], requests[0]["reasoning"]);
    let tools = requests[1]["tools"].as_array().unwrap();
    let names: Vec<_> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(
        names,
        [
            "find",
            "grep",
            "look_back",
            "ls",
            "read",
            "web_fetch",
            "web_search"
        ]
    );
}

/// An unrelated product's checkout with a valid map, one open gate included.
fn harbor(root: &Path) {
    let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/harness/tests/design_map");
    let work = root.join("work");
    for folder in [
        ".design-map/evidence",
        "crates/berths",
        "crates/tides",
        "apps/desk",
        "docs",
    ] {
        fs::create_dir_all(work.join(folder)).unwrap();
    }
    for name in ["map.json", "decisions.json", "evidence/tide-tables.json"] {
        fs::copy(from.join(name), work.join(".design-map").join(name)).unwrap();
    }
    fs::copy(from.join("workspace.txt"), work.join("Cargo.toml")).unwrap();
    for name in ["berths", "tides"] {
        fs::write(work.join("crates").join(name).join("Cargo.toml"), "").unwrap();
    }
}

fn map(rpc: &mut Rpc, id: u64, action: Value) -> (bool, String) {
    rpc.send(json!({"type":"map","id":id,"action":action}));
    let reply = rpc.until("map");
    assert_eq!(reply["id"], id);
    (
        reply["ok"].as_bool().unwrap(),
        reply["text"].as_str().unwrap().to_owned(),
    )
}

#[test]
fn a_door_loads_its_skill_sets_the_mode_and_sends_the_message() {
    let root = work();
    let gateway = Gateway::new(vec![write("first"), answer(), write("second"), answer()]);
    let mut rpc = Rpc::open(root.path(), &gateway, Format::Responses);
    rpc.send(json!({"type":"use_skill","id":1,"skill":"fw","text":"Why is it slow?"}));
    assert_eq!(
        rpc.until("skill_added"),
        json!({"type":"skill_added","id":1,"skill":"fw"})
    );
    assert_eq!(
        rpc.until("mode"),
        json!({"type":"mode","id":1,"mode":"plan"})
    );
    assert_eq!(rpc.until("accepted")["id"], 1);
    // The write is blocked without a question, which would fail `until`.
    rpc.until("done");
    assert_eq!(fs::read_dir(root.path().join("work")).unwrap().count(), 0);

    rpc.send(json!({"type":"use_skill","id":2,"skill":"fg"}));
    assert_eq!(rpc.until("skill_added")["skill"], "fg");
    assert_eq!(
        rpc.until("mode"),
        json!({"type":"mode","id":2,"mode":"default"})
    );
    let run = prompt(&mut rpc, 3, "Fix it.");
    let asked = rpc.until("permission");
    rpc.send(json!({"type":"use_skill","id":4,"skill":"fc","text":"Check it."}));
    assert_eq!(rpc.until("error")["cause"], "A run is in progress.");
    rpc.send(
        json!({"type":"decision","id":5,"run":run,"act":asked["act"],
        "revision":asked["revision"],"permission":asked["permission"],"allow":true}),
    );
    rpc.until("decision");
    rpc.until("done");
    rpc.send(json!({"type":"use_skill","id":6,"skill":"devkit/bug-fix"}));
    assert_eq!(rpc.until("skill_added")["skill"], "devkit/bug-fix");
    for (id, name) in [(7, "devkit/none"), (8, "fw/bug-fix")] {
        rpc.send(json!({"type":"use_skill","id":id,"skill":name,"text":"Go."}));
        assert!(rpc.until("error")["cause"].to_string().contains("/skills"));
    }
    rpc.finish(0);

    let requests = gateway.requests();
    assert_eq!(requests.len(), 4);
    let input = requests[0]["input"].to_string();
    let skill = input.find("Themis skill dw (Official, ").unwrap();
    assert!(skill < input.find("Why is it slow?").unwrap());
    assert!(input.contains("Mode: plan."));
    assert!(!requests[0].to_string().contains("design map"));
    let input = requests[2]["input"].to_string();
    assert!(input.contains("Themis skill dg (Official, "));
    assert!(input.contains("Mode: default."));
    assert_eq!(requests[2]["instructions"], requests[0]["instructions"]);
}

#[test]
fn a_door_works_by_its_current_and_old_name_with_the_same_page_and_mode() {
    let root = work();
    let gateway = Gateway::new(vec![answer()]);
    let mut rpc = Rpc::open(root.path(), &gateway, Format::Responses);
    let doors = [
        ("dw", "plan"),
        ("dg", "default"),
        ("dusw", "plan"),
        ("fg", "default"),
        ("dcvs", "plan"),
    ];
    for (id, (name, mode)) in (1..).zip(doors) {
        rpc.send(json!({"type":"use_skill","id":id,"skill":name}));
        // The receipt repeats the name that was asked for.
        assert_eq!(
            rpc.until("skill_added"),
            json!({"type":"skill_added","id":id,"skill":name})
        );
        assert_eq!(rpc.until("mode")["mode"], mode, "{name}");
    }
    prompt(&mut rpc, 9, "Go.");
    rpc.until("done");
    rpc.finish(0);
    let input = gateway.requests()[0]["input"].to_string();
    for (name, times) in [
        ("dw", 1),
        ("dg", 2),
        ("du", 1),
        ("dc", 1),
        ("swarm", 1),
        ("arena", 1),
    ] {
        let page = format!("Themis skill {name} (Official, ");
        assert_eq!(input.matches(&page).count(), times, "{name}");
    }
}

#[test]
fn a_fact_check_only_reads() {
    let root = work();
    let gateway = Gateway::new(vec![write("first"), answer()]);
    let mut rpc = Rpc::open(root.path(), &gateway, Format::Responses);
    rpc.send(json!({"type":"use_skill","id":1,"skill":"fc","text":"Check it."}));
    assert_eq!(rpc.until("skill_added")["skill"], "fc");
    assert_eq!(
        rpc.until("mode"),
        json!({"type":"mode","id":1,"mode":"plan"})
    );
    rpc.until("accepted");
    rpc.until("done");
    rpc.finish(0);
    assert!(!root.path().join("work/first.txt").exists());
}

#[test]
fn a_doors_ending_adds_its_skill_and_keeps_the_doors_mode() {
    let root = work();
    let names = [
        ("fwsw", "plan"),
        ("fgsw", "default"),
        ("fcvs", "plan"),
        ("fgvs", "default"),
        ("fusw", "plan"),
    ];
    let gateway = Gateway::new(names.iter().map(|_| answer()).collect());
    let mut rpc = Rpc::open(root.path(), &gateway, Format::Responses);
    for (id, (name, mode)) in (1..).zip(names) {
        rpc.send(json!({"type":"use_skill","id":id,"skill":name,"text":"Go."}));
        assert_eq!(
            rpc.until("skill_added"),
            json!({"type":"skill_added","id":id,"skill":name})
        );
        assert_eq!(rpc.until("mode")["mode"], mode, "{name}");
        rpc.until("accepted");
        rpc.until("done");
    }
    for (id, name) in [(8, "fwswvs"), (9, "sw"), (10, "fwsw/bug-fix")] {
        rpc.send(json!({"type":"use_skill","id":id,"skill":name}));
        assert!(rpc.until("error")["cause"].to_string().contains("/skills"));
    }
    rpc.finish(0);
    let requests = gateway.requests();
    let first = requests[0]["input"].to_string();
    let at = |text: &str| first.find(text).expect(text);
    assert!(at("Themis skill dw (Official, ") < at("Themis skill swarm (Official, "));
    assert!(at("Themis skill swarm (Official, ") < at("Go."));
    assert!(!first.contains("Themis skill arena"));
    let third = requests[2]["input"].to_string();
    assert!(third.contains("Themis skill dc (Official, "));
    assert!(third.contains("Themis skill arena (Official, "));
}

#[test]
fn a_projects_door_can_restrict_the_mode_but_not_lift_it() {
    let root = work();
    skill(root.path(), "fu", "Ours.");
    skill(root.path(), "fg", "Ours too.");
    let gateway = Gateway::new(vec![write("first"), answer()]);
    let mut rpc = Rpc::open(root.path(), &gateway, Format::Responses);
    rpc.send(json!({"type":"use_skill","id":1,"skill":"fu"}));
    assert_eq!(rpc.until("skill_added")["project"], true);
    assert_eq!(rpc.until("mode")["mode"], "plan");
    // The page carries the old name and also answers the current one.
    rpc.send(json!({"type":"use_skill","id":2,"skill":"dg","text":"Go."}));
    assert_eq!(rpc.until("skill_added")["project"], true);
    rpc.until("accepted");
    rpc.until("done");
    // The bundled ending does not make it the bundled door.
    rpc.send(json!({"type":"use_skill","id":3,"skill":"fgsw"}));
    assert_eq!(
        rpc.until("skill_added"),
        json!({"type":"skill_added","id":3,"skill":"fgsw","project":true})
    );
    rpc.send(json!({"type":"set_mode","id":4,"mode":"plan"}));
    assert_eq!(
        rpc.until("mode"),
        json!({"type":"mode","id":4,"mode":"plan"})
    );
    rpc.finish(0);
    assert!(!root.path().join("work/first.txt").exists());
}

#[test]
fn a_design_map_guides_the_model_and_records_only_checked_decisions() {
    let root = work();
    harbor(root.path());
    let gateway = Gateway::new(vec![answer(), answer(), answer()]);
    let mut rpc = Rpc::open(root.path(), &gateway, Format::Responses);
    let (ok, text) = map(&mut rpc, 1, json!("status"));
    assert!(ok && text.contains("Harbor (3 cards)") && text.contains("order-book"));
    let (ok, text) = map(&mut rpc, 2, json!("check"));
    assert!(ok && text.contains("valid: 3 cards"), "{text}");
    prompt(&mut rpc, 3, "Hello.");
    rpc.until("done");

    let (ok, text) = map(&mut rpc, 4, json!({"brief":{"card":"berths/waiting-list"}}));
    assert!(ok && text.contains("Keep arrival order"), "{text}");
    let (ok, text) = map(&mut rpc, 5, json!({"brief":{"card":"berths/none"}}));
    assert!(!ok && text.contains("berths/none"), "{text}");

    let folder = root.path().join("work/.design-map");
    let read =
        || ["map.json", "decisions.json"].map(|f| fs::read_to_string(folder.join(f)).unwrap());
    let before = read();
    let entry = |now: &str| {
        json!({"id":"order-book","kind":"decided","date":"2026-02-12",
            "title":"Rescue boats first","now":now,"item_ids":["berths/waiting-list"]})
        .to_string()
    };
    fs::write(root.path().join("outside.json"), entry("Taken.")).unwrap();
    for (id, bad) in [
        (6, entry(&"x".repeat(500))),
        (7, "{}".into()),
        (8, "../outside.json".into()),
        (9, "none.json".into()),
    ] {
        let action = json!({"record":{"entry":bad}});
        assert!(!map(&mut rpc, id, action).0);
        assert_eq!(read(), before);
    }
    fs::write(
        root.path().join("work/decision.json"),
        entry("Rescue boats go first."),
    )
    .unwrap();
    let action = json!({"record":{"entry":"decision.json","aligned":true}});
    // Another conversation is saving in the same folder.
    let turn = fs::File::open(&folder).unwrap();
    turn.lock().unwrap();
    let (ok, text) = map(&mut rpc, 19, action.clone());
    assert!(!ok && text.contains("Another conversation"), "{text}");
    assert_eq!(read(), before);
    drop(turn);
    let (ok, text) = map(&mut rpc, 10, action);
    assert!(ok && text.contains("order-book"), "{text}");
    assert!(read()[0].contains("Rescue boats go first."));
    assert!(map(&mut rpc, 11, json!("check")).0);
    prompt(&mut rpc, 12, "Next.");
    rpc.until("done");
    rpc.finish(0);

    // Opening it again adds the status only when it is new.
    let mut rpc = Rpc::open(root.path(), &gateway, Format::Responses);
    prompt(&mut rpc, 1, "Again.");
    rpc.until("done");
    rpc.finish(0);
    let requests = gateway.requests();
    let input = |n: usize| requests[n]["input"].to_string();
    assert!(input(0).contains("do not build them yet: berths/waiting-list."));
    assert!(!input(0).contains("Keep arrival order"));
    assert!(input(1).contains("The person opened this design map card"));
    assert!(input(1).contains("Rescue boats go first."));
    assert_eq!(input(2).matches("This folder has a design map").count(), 2);
}

#[test]
fn a_map_status_waits_for_a_recovered_answer() {
    let root = work();
    let gateway = Gateway::new(vec![write("first"), answer(), answer(), answer()]);
    let mut rpc = Rpc::open(root.path(), &gateway, Format::Responses);
    prompt(&mut rpc, 1, "Change the files.");
    rpc.until("permission");
    // Dropping the client kills the program while the answer waits.
    drop(rpc);
    harbor(root.path());
    let mut rpc = Rpc::open(root.path(), &gateway, Format::Responses);
    rpc.until("status");
    let asked = rpc.until("permission");
    rpc.send(
        json!({"type":"decision","id":2,"run":asked["run"],"act":asked["act"],
        "revision":asked["revision"],"permission":asked["permission"],"allow":false}),
    );
    rpc.until("decision");
    rpc.until("done");
    for id in [3, 4] {
        prompt(&mut rpc, id, "Next.");
        rpc.until("done");
    }
    rpc.finish(0);
    let requests = gateway.requests();
    let told = |n: usize| {
        let input = requests[n]["input"].to_string();
        input.matches("This folder has a design map").count()
    };
    assert_eq!([told(0), told(1), told(2), told(3)], [0, 0, 1, 1]);
}

#[test]
fn a_broken_map_is_reported_and_a_folder_without_one_stays_silent() {
    let root = work();
    let gateway = Gateway::new(vec![answer(), answer()]);
    let mut rpc = Rpc::open(root.path(), &gateway, Format::Responses);
    for (id, action) in [
        (1, json!("status")),
        (2, json!("check")),
        (3, json!({"brief":{"card":"a/b"}})),
        (4, json!({"record":{"entry":"{}"}})),
    ] {
        let (ok, text) = map(&mut rpc, id, action);
        assert!(!ok && text.contains("has no design map"), "{text}");
    }
    assert!(!root.path().join("work/.design-map").exists());
    prompt(&mut rpc, 5, "Hello.");
    rpc.until("done");
    rpc.finish(0);

    harbor(root.path());
    fs::remove_dir_all(root.path().join("work/crates/tides")).unwrap();
    let mut rpc = Rpc::open(root.path(), &gateway, Format::Responses);
    let (ok, text) = map(&mut rpc, 1, json!("check"));
    assert!(!ok && text.contains("live path does not exist"), "{text}");
    assert!(!map(&mut rpc, 2, json!("status")).0);
    prompt(&mut rpc, 3, "Hello again.");
    rpc.until("done");
    rpc.finish(0);
    let requests = gateway.requests();
    assert!(
        !requests[0]
            .to_string()
            .to_lowercase()
            .contains("design map")
    );
    assert!(requests[1].to_string().contains("does not pass its checks"));
}
