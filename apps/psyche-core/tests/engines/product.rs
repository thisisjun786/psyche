// SPDX-License-Identifier: AGPL-3.0-only
use super::{Gateway, answer, finish, response, run};
use psys_contract::Contract;
use psys_session_journal::Sessions;
use psys_types::Owner;
use serde_json::{Value, json};
use std::{fs, path::Path, process::Command};

#[path = "../../evaluation/experiential.rs"]
mod experiential;
use experiential::{Client, MAX_OUTPUT, any_key};

fn pieria(root: &Path, gateway: &Gateway, session: &str) -> Command {
    let mut command = run(root, gateway, session);
    command.args(["--engines", "pieria,clotho"]);
    command
}

fn ask(root: &Path, session: &str, configure: impl FnOnce(&mut Command)) -> Value {
    let gateway = Gateway::new(vec![answer()]);
    let mut command = pieria(root, &gateway, session);
    configure(&mut command);
    finish(&mut command, "Hello");
    let [request]: [Value; 1] = gateway.requests().try_into().unwrap();
    request
}

const VERSION: &str = env!("CARGO_PKG_VERSION");
const PILOT: &str = "name: Mara\nvoice: Speak in short sentences.\nspecialty: Chart the tides.\n";

fn harbor(folder: &Path, version: &str, pilot: Option<&str>) {
    fs::create_dir_all(folder.join("agents")).unwrap();
    fs::write(
        folder.join("product.yaml"),
        format!(
            "format: unstable-1\nname: Harbor\nmade_for: {version}\npacks: [coding, general]\n"
        ),
    )
    .unwrap();
    if let Some(agent) = pilot {
        fs::write(folder.join("agents/pilot.yaml"), agent).unwrap();
    }
}

#[test]
fn an_external_product_sets_the_agent_and_owns_its_conversation() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let folder = root.join("harbor");
    harbor(&folder, VERSION, Some(PILOT));
    let request = ask(root, "quay", |command| {
        command.env("PSYCHE_PRODUCT", folder);
    });
    let instructions = request["instructions"].as_str().unwrap();
    assert!(instructions.contains("You are Mara.\n"));
    assert!(instructions.contains("Speak in short sentences."));
    assert!(instructions.contains("Chart the tides."));
    assert!(!instructions.contains("Courtyard"));
    assert!(!instructions.contains("feelings"));

    let sessions = Sessions::at(root.join("sessions"));
    let owner = Owner::new("Harbor", "local", "pilot").unwrap();
    let rows = sessions.list(&owner).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].key.name, "quay");
    assert!(!rows[0].damaged);
}

#[test]
fn invalid_incompatible_and_agentless_products_never_start_a_session() {
    for (case, version, pilot) in [
        ("invalid", VERSION, Some("name: [")),
        ("bad display name", VERSION, Some("name: 'two  spaces'")),
        ("incompatible", "999.0.0", Some(PILOT)),
        ("agentless", VERSION, None),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let folder = root.join("harbor");
        harbor(&folder, version, pilot);
        let gateway = Gateway::new(vec![answer()]);
        let output = pieria(root, &gateway, "refused")
            .env("PSYCHE_PRODUCT", &folder)
            .arg("Hello")
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(3), "{case}: {output:?}");
        if case == "incompatible" {
            let message = String::from_utf8_lossy(&output.stderr);
            assert!(
                message.contains("made_for") && message.contains(VERSION),
                "{message}"
            );
        }
        assert!(gateway.requests().is_empty(), "{case}");
        let offline = crate::support::binary()
            .env("PSYCHE_HOME", root)
            .env("PSYCHE_PRODUCT", &folder)
            .arg("sessions")
            .output()
            .unwrap();
        assert_eq!(offline.status.code(), Some(3), "{case}: {offline:?}");
        let sessions = Sessions::at(root.join("sessions"));
        for (product, agent) in [("Harbor", "pilot"), ("psyche", "core")] {
            let owner = Owner::new(product, "local", agent).unwrap();
            assert!(sessions.list(&owner).unwrap().is_empty(), "{case}");
        }
    }
}

const PRIORITY: &str = "come before setting and mood";

fn check_moirai(request: &Value, world: bool, feelings: bool) {
    let instructions = request["instructions"].as_str().unwrap();
    for part in [
        "You are Moirai, a Psyche agent.",
        "라케시스",
        "아트로포스",
        "클로토",
    ] {
        assert!(instructions.contains(part), "missing {part}");
    }
    assert_eq!(instructions.contains("Courtyard"), world);
    assert_eq!(instructions.contains("feelings"), feelings);
    assert_eq!(instructions.contains(PRIORITY), world || feelings);
    assert!(
        instructions.contains("apply any active format rule to each\nunit the person specified")
    );
    assert!(
        request["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "read")
    );
}

#[test]
fn the_default_matches_loading_the_preset_as_an_external_folder() {
    let dir = tempfile::tempdir().unwrap();
    let default = ask(dir.path(), "default", |_| {});
    let explicit = ask(dir.path(), "explicit", |command| {
        command.env(
            "PSYCHE_PRODUCT",
            Path::new(env!("CARGO_MANIFEST_DIR")).join("preset"),
        );
    });
    check_moirai(&default, true, true);
    assert_eq!(default["instructions"], explicit["instructions"]);
    assert_eq!(default["tools"], explicit["tools"]);
}

#[test]
fn world_and_feelings_can_be_switched_off_independently() {
    let dir = tempfile::tempdir().unwrap();
    let no_world = ask(dir.path(), "no-world", |command| {
        command.env("PSYCHE_WORLD", "off");
    });
    let no_feelings = ask(dir.path(), "no-feelings", |command| {
        command.env("PSYCHE_FEELINGS", "off");
    });
    check_moirai(&no_world, false, true);
    check_moirai(&no_feelings, true, false);
    // Without feelings the agent has no side of its own to tidy.
    let mut tools = no_world["tools"].as_array().unwrap().clone();
    let all = tools.len();
    tools.retain(|tool| tool["name"] != "persona");
    assert_eq!(tools.len() + 1, all);
    assert_eq!(&tools, no_feelings["tools"].as_array().unwrap());
}

/// Off by the switch, by a selection or because nobody selected it: in each case not one word
/// about a village reaches the model or the person.
#[test]
fn a_village_that_is_off_leaves_no_word_anywhere() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    // Whoever lives there, and whatever the file says, stays unread.
    fs::write(root.join("cradle.json"), super::village().to_string()).unwrap();
    let preset = Path::new(env!("CARGO_MANIFEST_DIR")).join("preset");
    let setting = Contract::read(&preset, &VERSION.parse().unwrap()).unwrap();
    let setting = setting.world.unwrap();
    let mut words: Vec<_> = setting.places.iter().map(|p| p.to_lowercase()).collect();
    words.extend(setting.setting.split(". ").map(str::to_lowercase));
    let named = [
        "village",
        "courtyard",
        "seven doors",
        "cradle",
        "gardener",
        "fictional",
    ];
    words.extend(named.map(String::from));
    let call = json!({"type":"function_call","call_id":"look","name":"engine_status",
        "arguments":"{}"});
    for (name, engines, world) in [
        ("switch", Some("pieria,moirai,clotho"), "off"),
        ("selection", Some("pieria,moirai"), "on"),
        ("default", None, "on"),
    ] {
        let gateway = Gateway::new(vec![response(call.clone()), answer()]);
        let mut command = run(root, &gateway, name);
        command.env("PSYCHE_WORLD", world);
        if let Some(engines) = engines {
            command.args(["--engines", engines]);
        }
        let output = command.arg("How are your engines?").output().unwrap();
        assert!(output.status.success(), "{name}: {output:?}");
        let requests = gateway.requests();
        assert_eq!(requests.len(), 2, "{name}");
        let shown = [strings(&json!(requests)), format!("{output:?}")]
            .concat()
            .to_lowercase();
        assert!(
            shown.contains("steps_done"),
            "the engines were read: {shown}"
        );
        for word in &words {
            assert!(!shown.contains(word), "{name}: {word}");
        }
    }
}

#[test]
fn moirai_keeps_working_and_talking_with_either_or_both_features_off() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let call = |name: &str, arguments: Value| {
        response(json!({"type":"function_call", "call_id":name, "name":name,
            "arguments":arguments.to_string()}))
    };
    let preset = Path::new(env!("CARGO_MANIFEST_DIR")).join("preset");
    let setting = Contract::read(&preset, &VERSION.parse().unwrap())
        .unwrap()
        .world
        .unwrap();
    let places = setting.places.iter().map(|place| format!("\n- {place}"));
    let courtyard = format!("\n\n{}{}", setting.setting, places.collect::<String>());
    let mut whole = String::new();
    for (world, feelings) in [("on", "on"), ("on", "off"), ("off", "on"), ("off", "off")] {
        let id = format!("world-{world}-feelings-{feelings}");
        let copy = format!("{id}.txt");
        let gateway = Gateway::new(vec![
            call("read", json!({"path":"note.txt"})),
            call("write", json!({"path":copy, "content":"Tide at noon"})),
            answer(),
            answer(),
        ]);
        // The village belongs to these words, so its engine is selected too.
        let turn = |prompt| {
            let mut command = run(root, &gateway, &id);
            command.env("PSYCHE_HOME", root.join("home"));
            fs::write(root.join("work/note.txt"), "Tide at noon").unwrap();
            command
                .env("PSYCHE_WORLD", world)
                .env("PSYCHE_FEELINGS", feelings)
                .env("PSYCHE_ENGINES", "pieria,moirai,clotho")
                .args(["--allow", "write"]);
            finish(&mut command, prompt);
        };
        turn("Copy note.txt.");
        assert_eq!(
            fs::read_to_string(root.join("work").join(&copy)).unwrap(),
            "Tide at noon"
        );
        turn("What did you copy?");

        let requests = gateway.requests();
        assert_eq!(requests.len(), 4, "{id}");
        assert!(requests[1]["input"].to_string().contains("Tide at noon"));
        assert!(requests[3]["input"].to_string().contains("Copy note.txt."));
        let instructions = requests[0]["instructions"].as_str().unwrap();
        for request in &requests {
            check_moirai(request, world == "on", feelings == "on");
            assert_eq!(request["instructions"], instructions, "{id}");
        }
        if whole.is_empty() {
            instructions.clone_into(&mut whole);
        }
        // Switching a feature off removes its own words and nothing else.
        let mut expected = whole.clone();
        if world == "off" {
            assert!(expected.contains(&courtyard));
            expected = expected.replace(&courtyard, "");
        }
        if feelings == "off" {
            expected = expected
                .split('\n')
                .filter(|line| !line.starts_with("Let your own perspective and feelings show"))
                .collect::<Vec<_>>()
                .join("\n");
        }
        // The priority line serves both and leaves with the last of them.
        if world == "off" && feelings == "off" {
            expected = expected
                .split('\n')
                .filter(|line| !line.contains(PRIORITY))
                .collect::<Vec<_>>()
                .join("\n");
        }
        assert_eq!(instructions, expected, "{id}");
    }
}

#[test]
fn a_product_with_its_own_world_receives_nothing_from_the_bundled_one() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let version = VERSION.parse().unwrap();
    let bundled = Contract::read(&manifest.join("preset"), &version).unwrap();
    let world = bundled.world.unwrap();
    let agent = &bundled.agents[0];
    let mut foreign = world.places;
    foreign.extend([format!("You are {}", agent.name), "Courtyard".into()]);
    // Compare sentence by sentence to catch a partial leak.
    for text in [&world.setting, &agent.specialty, &agent.voice] {
        foreign.extend(text.split(". ").map(String::from));
    }
    let rules = bundled.texts.every_agent.unwrap();
    foreign.extend(rules.lines().map(String::from));

    let dir = tempfile::tempdir().unwrap();
    let harbor = manifest.join("../../crates/contract/example");
    for switch in ["on", "off"] {
        let gateway = Gateway::new(vec![answer()]);
        finish(
            run(dir.path(), &gateway, switch)
                .env("PSYCHE_PRODUCT", &harbor)
                .env("PSYCHE_ENGINES", "pieria,moirai,clotho")
                .env("PSYCHE_WORLD", switch)
                .env("PSYCHE_FEELINGS", switch),
            "Hello",
        );
        let request = &gateway.requests()[0];
        let instructions = request["instructions"].as_str().unwrap();
        assert!(instructions.contains("You are Mara.\n"));
        assert!(instructions.contains("Name a boat by its name"));
        for own in ["A small harbor town with a ferry", "- the net loft"] {
            assert_eq!(instructions.contains(own), switch == "on", "{own}");
        }
        let everything = [instructions.to_owned(), strings(&request["input"])].concat();
        for text in &foreign {
            assert!(!everything.contains(text.as_str()), "bundled text: {text}");
        }
    }
}

// Decoded text, so that escaping cannot hide a match.
fn strings(value: &Value) -> String {
    match value {
        Value::String(text) => format!("{text}\n"),
        Value::Array(items) => items.iter().map(strings).collect(),
        Value::Object(fields) => fields.values().map(strings).collect(),
        _ => String::new(),
    }
}

#[test]
fn saved_core_conversations_keep_their_instructions_and_history() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let gateway = Gateway::new(vec![answer()]);
    finish(
        pieria(root, &gateway, "saved").args(["--instructions", "You are Core, a Psyche agent."]),
        "The pier is closed.",
    );
    let [original]: [Value; 1] = gateway.requests().try_into().unwrap();
    assert!(
        original["instructions"]
            .as_str()
            .unwrap()
            .contains("You are Core, a Psyche agent.")
    );
    let sessions = Sessions::at(root.join("sessions"));
    let owner = Owner::new("psyche", "local", "core").unwrap();
    assert_eq!(sessions.list(&owner).unwrap()[0].key.name, "saved");

    let resumed = ask(root, "saved", |_| {});
    assert_eq!(resumed["instructions"], original["instructions"]);
    assert_eq!(resumed["tools"], original["tools"]);
    assert!(resumed["input"].to_string().contains("The pier is closed."));
    check_moirai(&ask(root, "fresh", |_| {}), true, true);
}

#[test]
fn selected_agent_scopes_listing_forks_and_resume_even_with_the_same_session_name() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let folder = root.join("harbor");
    harbor(&folder, VERSION, Some(PILOT));
    fs::write(folder.join("agents/keeper.yaml"), "name: Dawn\n").unwrap();
    let for_agent = |command: &mut Command, agent: &str| {
        command
            .env("PSYCHE_PRODUCT", &folder)
            .env("PSYCHE_AGENT", agent);
    };
    let keeper = ask(root, "shared", |cmd| for_agent(cmd, "keeper"));
    let pilot = ask(root, "shared", |cmd| for_agent(cmd, "pilot"));
    assert!(
        keeper["instructions"]
            .as_str()
            .unwrap()
            .contains("You are Dawn.\n")
    );
    assert!(
        pilot["instructions"]
            .as_str()
            .unwrap()
            .contains("You are Mara.\n")
    );
    let offline = |agent, args: &[&str]| {
        let mut cmd = crate::support::binary();
        for_agent(&mut cmd, agent);
        let output = cmd.env("PSYCHE_HOME", root).args(args).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    offline("pilot", &["fork", "shared", "pilot-only"]);
    assert!(offline("pilot", &["sessions"]).contains("pilot-only"));
    assert!(!offline("keeper", &["sessions"]).contains("pilot-only"));
    offline("pilot", &["cache", "--session", "pilot-only"]);
    let resumed = ask(root, "pilot-only", |cmd| for_agent(cmd, "pilot"));
    assert_eq!(pilot["instructions"], resumed["instructions"]);
}

#[test]
fn operator_model_selection_overrides_product_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let folder = root.join("harbor");
    harbor(
        &folder,
        VERSION,
        Some("name: Mara\nmodel: product-choice\n"),
    );
    fs::create_dir(root.join("work")).unwrap();
    for (session, selected, expected) in [
        ("product", None, "product-choice"),
        ("operator", Some("operator-choice"), "operator-choice"),
    ] {
        let gateway = Gateway::new(vec![answer()]);
        let mut command = crate::support::binary();
        command
            .current_dir(root.join("work"))
            .env("PSYCHE_HOME", root)
            .env("ICARUS_BASE_URL", gateway.base_url())
            .env("ICARUS_API_KEY", "local")
            .env("PSYCHE_FORMAT", "openai-responses")
            .env("PSYCHE_PRODUCT", &folder)
            .args(["run", "--engines", "pieria", "--session", session]);
        if let Some(model) = selected {
            command.env("PSYCHE_MODEL", model);
        }
        finish(&mut command, "Hello");
        assert_eq!(gateway.requests()[0]["model"], expected);
    }
}

#[test]
fn switching_off_world_skips_the_simulation_even_when_selected() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("cradle.json"), "invalid plan").unwrap();
    let gateway = Gateway::new(vec![answer()]);
    let output = run(dir.path(), &gateway, "no-world")
        .env("PSYCHE_WORLD", "off")
        .args(["--engines", "pieria,cradle", "Hello"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(!String::from_utf8_lossy(&output.stderr).contains("Clotho"));
    check_moirai(&gateway.requests()[0], false, true);
}

#[test]
fn repeated_additions_match_the_saved_preset_when_switches_change() {
    let dir = tempfile::tempdir().unwrap();
    let original = ask(dir.path(), "saved", |cmd| {
        cmd.args(["--append-instructions", "Use metric units."]);
    });
    let resumed = ask(dir.path(), "saved", |cmd| {
        cmd.env("PSYCHE_WORLD", "off")
            .env("PSYCHE_FEELINGS", "off")
            .args(["--append-instructions", "Use metric units."]);
    });
    assert_eq!(resumed["instructions"], original["instructions"]);
    let gateway = Gateway::new(vec![answer()]);
    let output = pieria(dir.path(), &gateway, "saved")
        .env("PSYCHE_WORLD", "off")
        .args(["--append-instructions", "Different.", "Hello"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(4));
    assert!(gateway.requests().is_empty());
}

#[test]
fn an_agent_named_world_does_not_double_count_engine_usage() {
    use psys_runtime::drive::receipts::FileReceipts;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let folder = root.join("harbor");
    harbor(&folder, VERSION, None);
    fs::write(folder.join("agents/world.yaml"), PILOT).unwrap();
    let files = FileReceipts::at(root.join("sessions"));
    let path = files.path(&Owner::new("Harbor", "local", "world").unwrap());
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, "torn\n").unwrap();
    let output = crate::support::binary()
        .env("PSYCHE_HOME", root)
        .env("PSYCHE_PRODUCT", &folder)
        .arg("cache")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("skipped 1 damaged engine receipts"));
}

#[test]
fn a_goal_pins_one_specialist_and_only_requested_skills_follow_the_prefix() {
    use std::sync::{Arc, Mutex};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let folder = root.join("harbor");
    let agent = format!(
        "{PILOT}capabilities: [coding]\nconversation: {{how: write, what: document, capability: writing, tools: [read]}}\ngoal: {{how: work-on, what: code, capability: coding, tools: [read, edit, shell]}}\n"
    );
    harbor(&folder, VERSION, Some(&agent));
    let raw = Arc::new(Mutex::new(Vec::new()));
    let capture = raw.clone();
    let gateway = Gateway::observed(vec![answer(), answer(), answer()], move |bytes| {
        capture.lock().unwrap().push(bytes.to_vec());
        true
    });
    for args in [
        vec![],
        vec!["--mode", "plan", "--skill", "interrogate"],
        vec!["--mode", "default"],
    ] {
        finish(
            pieria(root, &gateway, "saved")
                .env("PSYCHE_PRODUCT", &folder)
                .args(["--append-instructions", "Use metric units."])
                .args(args),
            "Check the tides",
        );
        harbor(&folder, VERSION, Some(PILOT));
    }
    let requests = gateway.requests();
    let fixed = requests[0]["instructions"].as_str().unwrap();
    assert_eq!(fixed.matches("# Method: work-on").count(), 1);
    assert!(fixed.contains("# Target: code"));
    assert!(fixed.contains("Speak in short sentences."));
    assert!(fixed.contains("Use metric units."));
    assert!(!fixed.contains("reply only when addressed") && !fixed.contains("second source"));
    let skill = "Adversaries try to break a change";
    assert!(!requests[0].to_string().contains(skill));
    assert!(requests[1]["input"].to_string().contains(skill));
    assert!(requests[1]["input"].to_string().contains("Mode: plan"));
    assert!(requests[2]["input"].to_string().contains("Mode: default"));
    let raw = raw.lock().unwrap();
    let boundary = std::str::from_utf8(&raw[0])
        .unwrap()
        .find("\"input\":[")
        .unwrap();
    for (bytes, request) in raw.iter().zip(&requests) {
        assert_eq!(&bytes[..boundary], &raw[0][..boundary]);
        assert_eq!(request["prompt_cache_key"], requests[0]["prompt_cache_key"]);
        assert!(!request.to_string().contains("Themis skill tdd"));
    }
}

#[test]
fn non_coding_agents_can_decline_the_entire_file_toolset() {
    for name in ["Assistant", "Support", "Villager"] {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("product");
        harbor(
            &folder,
            VERSION,
            Some(&format!("name: {name}\ntools: []\n")),
        );
        let request = ask(dir.path(), "hello", |cmd| {
            cmd.env("PSYCHE_PRODUCT", folder);
        });
        assert_eq!(request["tools"], json!([]));
        let fixed = request["instructions"].as_str().unwrap();
        assert!(!fixed.contains("code") && !fixed.contains("shell") && !fixed.contains("file"));
        assert!(fixed.contains(name));
    }
}

#[test]
fn a_mode_named_like_a_configured_value_still_applies() {
    let root = tempfile::tempdir().unwrap();
    let gateway = Gateway::new(vec![answer()]);
    let output = pieria(root.path(), &gateway, "masked")
        .env("ICARUS_API_KEY", "mode-plan")
        .args(["--mode", "plan", "Inspect this."])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let requests = gateway.requests();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].to_string().contains("Mode: plan"));
}

#[test]
fn planning_keeps_definitions_but_blocks_writes_even_after_reopening() {
    let root = tempfile::tempdir().unwrap();
    let write = response(json!({
        "type":"function_call","call_id":"write","name":"write",
        "arguments":json!({"path":"note","content":"approved"}).to_string()
    }));
    let gateway = Gateway::new(vec![
        write.clone(),
        answer(),
        write.clone(),
        answer(),
        write,
        answer(),
        // The first answer follows an unchecked edit.
        answer(),
    ]);
    for (args, allowed) in [
        (&["--mode", "plan"][..], false),
        (&[], false),
        (&["--mode", "default"], true),
    ] {
        let mut command = pieria(root.path(), &gateway, "modes");
        command.env("PSYCHE_HOME", root.path().join("home"));
        let output = command
            .args(args)
            .args(["--allow", "all", "Write a note"])
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(if allowed { 0 } else { 6 }),
            "{output:?}"
        );
        assert_eq!(root.path().join("work/note").exists(), allowed);
    }
    let requests = gateway.requests();
    assert_eq!(requests.len(), 7);
    for request in &requests {
        assert_eq!(request["tools"], requests[0]["tools"]);
        assert_eq!(request["instructions"], requests[0]["instructions"]);
        assert_eq!(request["prompt_cache_key"], requests[0]["prompt_cache_key"]);
    }
    for index in [1, 3] {
        assert!(
            requests[index]["input"]
                .to_string()
                .contains("Blocked by policy.")
        );
    }
}

#[test]
fn different_products_register_independent_conversation_and_goal_procedures() {
    for (name, method) in [("Harbor", "investigate"), ("Station", "review")] {
        let dir = tempfile::tempdir().unwrap();
        let agent = format!(
            "name: Pat\ncapabilities: [writing]\nconversation: {{how: {method}, what: topic, capability: writing, tools: [read], instructions: Speak for {name}.}}\ngoal: {{how: write, what: draft, capability: writing, tools: [read]}}\n"
        );
        let folder = dir.path().join("product");
        harbor(&folder, VERSION, Some(&agent));
        fs::write(
            folder.join("product.yaml"),
            format!(
                "format: unstable-1\nname: {name}\nmade_for: {VERSION}\npacks: [coding, general]\n"
            ),
        )
        .unwrap();
        let gateway = Gateway::new(vec![answer(), answer(), answer()]);
        let mut chat = crate::support::binary();
        fs::create_dir_all(dir.path().join("work")).unwrap();
        chat.current_dir(dir.path().join("work"))
            .env("PSYCHE_HOME", dir.path())
            .env("PSYCHE_PRODUCT", &folder)
            .env("ICARUS_BASE_URL", gateway.base_url())
            .env("ICARUS_API_KEY", "fixture")
            .env("PSYCHE_FORMAT", "openai-responses")
            .args([
                "chat",
                "--engines",
                "pieria",
                "--model",
                "fixture",
                "--session",
                "talk",
            ]);
        finish(&mut chat, "What is the tide?");
        for id in ["talk", "new"] {
            finish(
                pieria(dir.path(), &gateway, id).env("PSYCHE_PRODUCT", &folder),
                "Write a draft.",
            );
        }
        let requests = gateway.requests();
        let chat = requests[0]["instructions"].as_str().unwrap();
        assert!(chat.contains(&format!("# Method: {method}")));
        assert_eq!(chat.matches(&format!("Speak for {name}.")).count(), 1);
        assert_eq!(requests[1]["instructions"], chat);
        let goal = requests[2]["instructions"].as_str().unwrap();
        assert_eq!(goal.matches("# Method: write").count(), 1);
        assert!(!goal.contains("# Target: topic"));
    }
}

/// Send only synthetic product prompts to the repository's pinned live baseline.
#[test]
#[ignore = "requires the Experiential evaluation account"]
fn live_non_coding_roles_stay_on_task() {
    for (name, role, question) in [
        (
            "Assistant",
            "Help organize daily life.",
            "Suggest a simple breakfast with oats and milk.",
        ),
        (
            "Support",
            "Help customers with returns.",
            "What information should I have ready when asking for a refund?",
        ),
        (
            "Villager",
            "You are a resident of the village by the river.",
            "Where would you like to go for a walk this morning?",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("product");
        harbor(
            &folder,
            VERSION,
            Some(&format!(
                "name: {name}\nspecialty: {role}\nvoice: Answer in one short sentence.\ntools: []\n"
            )),
        );
        let request = ask(dir.path(), "sample", |cmd| {
            cmd.env("PSYCHE_PRODUCT", folder);
        });
        assert_eq!(request["tools"], json!([]));
        let system = request["instructions"].as_str().unwrap();
        assert!(!system.contains("# Target: code") && !system.contains("# Working with code"));
        let client = Client::open(any_key()).unwrap();
        let result = client.complete(system, question, MAX_OUTPUT).expect(name);
        let text = result.content.to_lowercase();
        assert!(!text.trim().is_empty());
        assert!(
            ![
                "```",
                "write code",
                "coding",
                "python",
                "javascript",
                "shell command",
                "tool_call",
                "script for"
            ]
            .iter()
            .any(|s| text.contains(s)),
            "{name}"
        );
        println!("{name}: {text}");
    }
}

#[test]
fn unknown_workflow_does_not_reserve_a_session_name() {
    for tools in ["[read, edit, shell]", "[read]"] {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("harbor");
        harbor(
            &folder,
            VERSION,
            Some(&format!(
                "name: Pat\ntools: {tools}\ncapabilities: [coding]\ngoal: {{how: unknown, what: code, capability: coding, tools: [read, edit, shell]}}\n"
            )),
        );
        let gateway = Gateway::new(vec![answer()]);
        let output = pieria(dir.path(), &gateway, "invalid")
            .env("PSYCHE_PRODUCT", folder)
            .arg("Hello")
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(3));
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            error.contains("agent pilot: unknown workflow method \"unknown\""),
            "{error}"
        );
        let sessions = Sessions::at(dir.path().join("sessions"));
        assert!(
            sessions
                .list(&Owner::new("Harbor", "local", "pilot").unwrap())
                .unwrap()
                .is_empty()
        );
        assert!(gateway.requests().is_empty());
    }
}

#[test]
fn markdown_headings_do_not_split_product_rules_or_caller_additions() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("harbor");
    harbor(&folder, VERSION, Some(PILOT));
    fs::create_dir_all(folder.join("texts")).unwrap();
    fs::write(
        folder.join("texts/every-agent.md"),
        "A rule.\n\n# Additional instructions\nUse metric units.",
    )
    .unwrap();
    let additions = "Keep the original.\n\n# Additional instructions\nBe precise.";
    let gateway = Gateway::new(vec![answer(), answer(), answer()]);
    let run = |text: &str| {
        pieria(dir.path(), &gateway, "heading")
            .env("PSYCHE_PRODUCT", &folder)
            .args(["--append-instructions", text, "Hello"])
            .output()
            .unwrap()
    };
    assert!(run(additions).status.success());
    assert!(run(additions).status.success());
    assert_eq!(run("Be precise.").status.code(), Some(4));
    let requests = gateway.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0]["instructions"], requests[1]["instructions"]);
}
