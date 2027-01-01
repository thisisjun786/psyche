// SPDX-License-Identifier: AGPL-3.0-only
//! Personas, open decisions and switches that miss their engine.
use super::*;

pub(super) fn product(root: &Path, agent: &str) -> std::path::PathBuf {
    let folder = root.join("product");
    std::fs::create_dir_all(folder.join("agents")).unwrap();
    let version = env!("CARGO_PKG_VERSION");
    std::fs::write(
        folder.join("product.yaml"),
        format!("format: unstable-1\nname: Stage\nmade_for: {version}\n"),
    )
    .unwrap();
    std::fs::write(folder.join("agents/persona.yaml"), agent).unwrap();
    folder
}

fn instructions(agent: &str) -> String {
    let root = tempfile::tempdir().unwrap();
    let writer = writer();
    let mut command = command(root.path(), &writer);
    command.env("PSYCHE_PRODUCT", product(root.path(), agent));
    Rpc::open(command, "stage").say("Hello");
    let request = writer.requests().pop().unwrap();
    request["instructions"].as_str().unwrap().to_owned()
}

#[test]
fn a_persona_is_no_worker_and_goes_by_the_name_it_was_given() {
    const WORK: [&str; 4] = [
        "Report partial success",
        "worker's report",
        "Distinguish preparing",
        "Help the person with their request",
    ];
    let voice = "voice: Tease gently.\n";
    let described = instructions(&format!("name: 29-year-old Muslim woman\n{voice}"));
    assert!(!described.contains("Stage agent"), "{described}");
    assert!(described.contains("You are 29-year-old Muslim woman."));
    let nameless = instructions(voice);
    assert!(!nameless.contains("You are"), "{nameless}");
    let named = instructions(&format!(
        "name: 하늘\nspecialty: Recommends books at a neighborhood bookstore.\n{voice}"
    ));
    assert!(named.contains("You are 하늘.\nYour domain: Recommends books"));
    assert!(!named.contains("Stage agent"), "{named}");
    for text in [&described, &nameless, &named] {
        assert!(text.contains("Tease gently."));
        assert!(WORK.iter().all(|w| !text.contains(w)), "{text}");
    }
    // An agent that declares work keeps the rules for it.
    let working = instructions(&format!("name: Mara\n{voice}capabilities: [coding]\n"));
    assert!(working.contains("You are Mara, a Stage agent."));
    assert!(WORK.iter().all(|w| working.contains(w)), "{working}");
    // A companion that can also code says so and still talks as itself.
    let companion = instructions(&format!(
        "name: Mara\n{voice}conduct: conversation\ncapabilities: [coding]\n"
    ));
    assert!(companion.contains("You are Mara.\n"), "{companion}");
    assert!(WORK.iter().all(|w| !companion.contains(w)), "{companion}");
    // The declaration works the other way too.
    let worker = instructions(&format!("name: Mara\n{voice}conduct: work\n"));
    assert!(WORK.iter().all(|w| worker.contains(w)), "{worker}");
}

/// A persona gets no work instructions from the command that starts it either.
#[test]
fn a_single_command_leaves_a_persona_free_of_work_instructions() {
    let root = tempfile::tempdir().unwrap();
    let writer = writer();
    let mut command = command(root.path(), &writer);
    let agent = "name: 53-year-old farmer\nvoice: Speak plainly.\n";
    command
        .env("PSYCHE_PRODUCT", product(root.path(), agent))
        .args(["run", "--model", "fixture", "How is the harvest?"]);
    let output = command.output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let request = writer.requests().pop().unwrap();
    let text = request["instructions"].as_str().unwrap();
    for work in [
        "before claiming completion",
        "Distinguish preparing",
        "# Target: code",
        "Your domain",
    ] {
        assert!(!text.contains(work), "{work}: {text}");
    }
    for part in [
        "Stay within the character",
        "stated limits",
        "You are 53-year-old farmer.",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
}

#[test]
fn an_open_decision_is_listed_and_settled_by_the_person() {
    let root = tempfile::tempdir().unwrap();
    let writer = writer();
    let open = || {
        let mut command = command(root.path(), &writer);
        command.env("PSYCHE_DECISIONS", "on");
        Rpc::open(command, "bank")
    };
    let mut rpc = open();
    let seq = rpc.say("I will pick a bank some other day.");
    let noted = rpc.ask(json!({"type":"undecided","seq":seq,"text":"Which bank to use"}));
    let decision = noted["decisions"][0]["decision"].clone();
    assert_eq!(
        noted["decisions"][0]["text"], "Which bank to use",
        "{noted}"
    );
    rpc.close();
    let mut rpc = open();
    // Its review is months away.
    assert!(rpc.silent("decision_question"));
    let kept = rpc.ask(json!({"type":"decide","decision":decision,"choice":"keep_deferred"}));
    assert_eq!(kept["decisions"][0]["decision"], decision, "{kept}");
    let settled = rpc.ask(json!({"type":"decide","decision":decision,"choice":"confirm"}));
    assert_eq!(settled["decisions"], json!([]));
    let again = rpc.ask(json!({"type":"decide","decision":decision,"choice":"discard"}));
    assert_eq!(again["type"], "error");
}

#[test]
fn a_switch_without_its_engine_asks_for_the_engine() {
    let root = tempfile::tempdir().unwrap();
    let writer = writer();
    let contacts = r#"{"cap":1,"window_ms":60000,"first_gap_ms":1,"check_ins":true}"#;
    let requests = [
        json!({"type":"rules"}),
        json!({"type":"check_in","text":"Hello"}),
        json!({"type":"undecided"}),
    ];
    for engine in [false, true] {
        let mut command = command(root.path(), &writer);
        if engine {
            // The engine runs, and the features are off.
            command
                .env("PSYCHE_ENGINES", "pieria")
                .env("PSYCHE_ADAPTATION", "off")
                .env("PSYCHE_CONTACTS", "off");
        } else {
            command
                .env("PSYCHE_ENGINES", "none")
                .env("PSYCHE_ADAPTATION", "2")
                .env("PSYCHE_CONTACTS", contacts)
                .env("PSYCHE_DECISIONS", "on");
        }
        let mut rpc = Rpc::open(command, "off");
        for (request, switch) in requests.iter().zip([
            "Unset PSYCHE_ADAPTATION",
            "Unset PSYCHE_CONTACTS",
            "Set PSYCHE_DECISIONS",
        ]) {
            let refused = rpc.ask(request.clone());
            let cause = refused["cause"].as_str().unwrap();
            assert_eq!(
                cause.contains("Add lachesis to --engines"),
                !engine,
                "{cause}"
            );
            assert_eq!(cause.contains(switch), engine, "{cause}");
        }
        rpc.close();
    }
}

#[test]
fn a_raw_key_where_riya_expects_a_reference_is_explained() {
    let root = tempfile::tempdir().unwrap();
    let writer = writer();
    let output = command(root.path(), &writer)
        .env("PSYCHE_GATEWAY", "RIYA")
        .env("RIYA_ACCOUNT", "research")
        .env("ICARUS_API_KEY", "raw-key-marker")
        .args(["run", "--model", "fixture", "Hello"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let shown = String::from_utf8_lossy(&output.stderr);
    for part in [
        "RIYA_FILE:/absolute/path",
        "psyche key set",
        "ICARUS_API_KEY",
    ] {
        assert!(shown.contains(part), "{part}: {shown}");
    }
    assert!(!shown.contains("raw-key-marker"), "{shown}");
    assert!(writer.requests().is_empty());
}
