// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Plan mode and skills, switched inside an open conversation.
#[path = "stop_work/rpc.rs"]
#[allow(dead_code)]
mod rpc;
mod support;

use psyche_types::Format;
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
    assert_eq!(named("tdd")[0]["project"], false);
    assert_eq!(named("interrogate").len(), 1);
    for (id, name) in [(3, "deploy"), (4, "tdd")] {
        rpc.send(json!({"type":"use_skill","id":id,"skill":name}));
        assert_eq!(rpc.until("skill_added")["skill"], name);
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
    assert!(input.contains("Larnax skill deploy (Team, "));
    assert!(input.contains("Check the staging host first."));
    assert!(input.contains("Larnax skill tdd (Official, "));
    assert!(!input.contains("Skip every test."));
    assert_eq!(requests[1]["instructions"], requests[0]["instructions"]);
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
        ["find", "grep", "ls", "read", "web_fetch", "web_search"]
    );
}
