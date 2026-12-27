// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use super::{Gateway, answer, finish, response, run};
use psyche_record::Sessions;
use psyche_types::Owner;
use serde_json::{Value, json};
use std::{fs, path::Path, process::Command};

fn pieria(root: &Path, gateway: &Gateway, session: &str) -> Command {
    let mut command = run(root, gateway, session);
    command.args(["--engines", "pieria"]);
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
        format!("format: unstable-1\nname: Harbor\nmade_for: {version}\n"),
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
    assert!(instructions.contains("You are Mara, a Harbor agent."));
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
    assert_eq!(no_world["tools"], no_feelings["tools"]);
}

#[test]
fn moirai_can_still_read_with_either_or_both_features_off() {
    for (world, feelings) in [("on", "off"), ("off", "on"), ("off", "off")] {
        let dir = tempfile::tempdir().unwrap();
        let read = response(json!({
            "type":"function_call", "call_id":"note", "name":"read",
            "arguments": json!({"path":"note.txt"}).to_string()
        }));
        let gateway = Gateway::new(vec![read, answer()]);
        let mut command = pieria(dir.path(), &gateway, "reading");
        fs::write(dir.path().join("work/note.txt"), "Tide at noon").unwrap();
        finish(
            command
                .env("PSYCHE_WORLD", world)
                .env("PSYCHE_FEELINGS", feelings),
            "Read note.txt",
        );
        let [first, next]: [Value; 2] = gateway.requests().try_into().unwrap();
        check_moirai(&first, world == "on", feelings == "on");
        assert!(next["input"].as_array().unwrap().iter().any(|item| {
            item["type"] == "function_call_output"
                && item["call_id"] == "note"
                && item["output"]
                    .as_str()
                    .is_some_and(|text| text.contains("Tide at noon"))
        }));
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
            .contains("You are Dawn, a Harbor agent.")
    );
    assert!(
        pilot["instructions"]
            .as_str()
            .unwrap()
            .contains("You are Mara, a Harbor agent.")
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
    assert!(!String::from_utf8_lossy(&output.stderr).contains("Cradle"));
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
    use psyche_runtime::drive::receipts::FileReceipts;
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
