// SPDX-License-Identifier: AGPL-3.0-only
//! The manual that `product_guide` and `psyche guide` read says what this version does.
#[allow(dead_code)]
mod support;

use psys::guide::manual;
use psys_kit::guide::TOPIC_BYTES;
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    sync::LazyLock,
};
use support::Gateway;

/// A file of this application or an engine, without comments and tests.
struct Source {
    path: PathBuf,
    code: String,
}

static SOURCES: LazyLock<Vec<Source>> = LazyLock::new(|| {
    let app = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut folders = vec![app.join("src"), app.join("terminal")];
    for entry in fs::read_dir(app.join("../../crates")).unwrap() {
        folders.push(entry.unwrap().path().join("src"));
    }
    let mut sources = Vec::new();
    while let Some(folder) = folders.pop() {
        // A crate of a group, such as packs, has its sources one level deeper.
        let Ok(entries) = fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else if path.extension().is_some_and(|kind| kind == "rs") {
                let text = fs::read_to_string(&path).unwrap();
                let code = text.split("#[cfg(test)]\nmod tests {").next().unwrap();
                let code = code.lines().filter(|l| !l.trim_start().starts_with("//"));
                let code = code.collect::<Vec<_>>().join("\n");
                sources.push(Source { path, code });
            }
        }
    }
    sources
});

/// Whether code outside of the help texts has this exact string. A help text holds
/// such a name only among other words.
fn known(word: &str, owner: Option<&str>) -> bool {
    let literal = format!("\"{word}\"");
    let app = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    SOURCES.iter().any(|source| {
        let own = owner.is_none_or(|owner| {
            source.path.strip_prefix(&app).is_ok_and(|path| {
                path.components()
                    .any(|part| Path::new(part.as_os_str()).file_stem() == Some(owner.as_ref()))
            })
        });
        own && source.code.contains(&literal)
    })
}

/// The module that reads the words after a command.
fn owner(command: &str) -> &str {
    match command {
        "worker" => "fleet",
        "login" | "logout" | "accounts" => "subscription",
        "backup" | "restore" => "maintenance",
        "feedback" => "corpus",
        "scenario" => "scenarios",
        "t3" | "chat" | "run" | "rpc" | "sessions" | "resume" | "fork" | "cache" => "cli",
        "start" | "stop" | "status" | "migrate" => "service",
        "verify" | "rollback" => "maintenance",
        other => other,
    }
}

fn leading(text: &str, belongs: impl Fn(char) -> bool) -> &str {
    &text[..text.find(|c| !belongs(c)).unwrap_or(text.len())]
}

/// Every command, option and setting in `text` that the code does not have.
fn faults(text: &str) -> BTreeSet<String> {
    let mut faults = BTreeSet::new();
    let word = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
    for line in text.lines() {
        // Options of other programs: what Cargo gets, and what a job runs after --.
        let line = line.split("cargo ").next().unwrap();
        let line = match line.split_once(" -- ") {
            Some((own, _)) if own.contains("psyche ") => own,
            _ => line,
        };
        for (at, _) in line.match_indices("psyche ") {
            let rest = &line[at + "psyche ".len()..];
            let command = leading(rest, word);
            // A help text also says "Jobs of psyche fleet need neither".
            let prose = |word| matches!(word, "and" | "or" | "need" | "without");
            if command.is_empty() || command.starts_with('-') || prose(command) {
                continue;
            }
            let help = support::binary().args([command, "--help"]).output();
            let help = help.unwrap();
            if !help.status.success() {
                faults.insert(format!("psyche {command}"));
                continue;
            }
            // A command without subcommands takes free words.
            let rest = rest[command.len()..].trim_start_matches(' ');
            let free = ["guide", "run", "chat", "resume", "fork", "models", "space"];
            let spaced = line[at + "psyche ".len() + command.len()..].starts_with(' ');
            if spaced && !free.contains(&command) {
                let many = leading(rest, |c| word(c) || c == '|');
                for action in many
                    .split('|')
                    .filter(|a| !a.is_empty() && !a.starts_with('-'))
                {
                    // A provider is known by the name of its gateway.
                    let gateway = format!("{action}-subscription");
                    let here = |word: &str| known(word, Some(owner(command)));
                    if !prose(action) && !here(action) && !here(&gateway) {
                        faults.insert(format!("psyche {command} {action}"));
                    }
                }
            }
        }
        for (at, _) in line.match_indices("--") {
            let option = leading(&line[at..], word);
            let apart = !line[..at].ends_with(|c: char| c == '-' || c.is_alphanumeric());
            if apart && option.len() > 2 && !known(option, None) {
                faults.insert(option.into());
            }
        }
        for (at, _) in line.match_indices("PSYCHE_") {
            let name = leading(&line[at..], |c| {
                c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'
            });
            // The rest of this name is the person's own, or that of a service.
            let family = line[at + name.len()..].starts_with('*')
                && SOURCES
                    .iter()
                    .any(|source| source.code.contains(&format!("\"{name}")));
            if !name.starts_with("PSYCHE_KEY_") && !family && !known(name, None) {
                faults.insert(name.into());
            }
        }
    }
    faults
}

#[test]
fn every_command_option_and_setting_of_the_manual_is_in_the_code() {
    let manual = manual();
    let found = manual
        .topics
        .iter()
        .map(|topic| (topic.name, faults(&topic.text)));
    let found: Vec<_> = found.filter(|(_, faults)| !faults.is_empty()).collect();
    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn a_command_option_or_setting_that_is_gone_is_found() {
    let text = "Run `psyche moor`, `psyche fleet moor` or psyche run --moor with PSYCHE_MOOR=1 \
        and PSYCHE_KEY_MOOR.";
    let found = ["--moor", "PSYCHE_MOOR", "psyche fleet moor", "psyche moor"];
    assert_eq!(faults(text), found.map(String::from).into());
}

#[test]
fn every_topic_has_a_name_of_its_own_and_fits_one_answer() {
    let manual = manual();
    let names: BTreeSet<_> = manual.topics.iter().map(|topic| topic.name).collect();
    assert_eq!(names.len(), manual.topics.len());
    let first = format!("Psyche {}, manual", env!("CARGO_PKG_VERSION"));
    let contents = manual.page(None).unwrap();
    assert!(contents.starts_with(&first) && contents.contains("engine_status"));
    assert!(contents.len() <= TOPIC_BYTES / 2, "{}", contents.len());
    for name in names {
        let page = manual.page(Some(name)).unwrap();
        assert!(page.starts_with(&format!("{first}: {name}\n")), "{name}");
        assert!(
            page.len() <= TOPIC_BYTES,
            "split {name}, which has {} bytes",
            page.len()
        );
    }
}

#[test]
fn the_parts_of_the_command_help_are_all_of_it() {
    let manual = manual();
    let parts = manual
        .topics
        .iter()
        .filter(|topic| topic.name.split('/').next() == Some("commands"))
        .map(|topic| topic.text.as_str());
    let help = support::binary().arg("--help").output().unwrap();
    let help = String::from_utf8(help.stdout).unwrap();
    let lines = |text: &str| {
        let lines = text.lines().filter(|line| !line.trim().is_empty());
        lines.map(str::to_owned).collect::<Vec<_>>()
    };
    assert_eq!(
        lines(&parts.collect::<Vec<_>>().join("\n")),
        lines(&help),
        "a part of the help is in no topic"
    );
}

/// Spaces are opened by talking. A file of an earlier version is read and never asked for.
#[test]
fn nothing_teaches_how_to_write_a_world_file() {
    let help = support::binary().arg("--help").output().unwrap();
    let help = String::from_utf8(help.stdout).unwrap();
    assert!(help.contains("Spaces open by talking") && !help.contains("cradle.json"));
    let manual = manual();
    let naming = manual.topics.iter();
    let naming: Vec<_> = naming
        .filter(|topic| topic.text.contains("cradle.json"))
        .collect();
    assert_eq!(naming.len(), 1);
    assert_eq!(naming[0].name, "world");
    assert!(naming[0].text.contains("is read as before"));
    assert!(!naming[0].text.contains("```json"));
}

#[test]
fn one_search_finds_the_part_that_answers_a_question() {
    let manual = manual();
    for (question, topic, answer) in [
        (
            "limit memory characters per message",
            "models",
            "PSYCHE_RECALL_CHARS",
        ),
        ("How do I go back after an update?", "", "psyche rollback"),
        ("exit codes", "commands/run", "130 stopped"),
        ("plan mode", "", "--mode default|plan"),
        ("quiet hours", "memory/contacts", "uiet hours"),
        ("phone telegram voice message", "telegram", "oice"),
        ("install PostgreSQL pgvector", "memory/storage", "pgvector"),
        ("fork a session", "", "psyche fork"),
        ("review what-if spaces", "spaces", "what-if"),
    ] {
        let found = manual.search(question);
        assert!(found.contains(answer), "{question}: {found}");
        assert!(found.contains(&format!("[{topic}")), "{question}: {found}");
        assert!(
            found.len() <= TOPIC_BYTES / 2 + 300,
            "{question}: {}",
            found.len()
        );
    }
    let none = manual.search("zyzzyva");
    assert!(none.contains("Nothing matches") && none.contains("fleet/setup"));
    let shown = support::binary()
        .args(["guide", "--search", "exit", "codes"])
        .output()
        .unwrap();
    assert!(shown.status.success());
    assert_eq!(
        String::from_utf8(shown.stdout).unwrap(),
        manual.search("exit codes")
    );
}

fn reply(item: &Value) -> String {
    let event = json!({"type":"response.completed","response":{"output":[item],
        "usage":{"input_tokens":1000,"output_tokens":50}}});
    format!("data: {event}\n\n")
}

#[test]
fn the_tool_answers_in_plan_mode_and_leaves_the_instructions_and_tools_alone() {
    let root = tempfile::tempdir().unwrap();
    let look = |id: &str, args: &Value| {
        reply(
            &json!({"type":"function_call","call_id":id,"name":"product_guide",
            "arguments":args.to_string()}),
        )
    };
    let gateway = Gateway::new(vec![
        look("a", &json!({})),
        look("b", &json!({"topic":"fleet"})),
        look("c", &json!({"topic":"commands"})),
        look("d", &json!({"search":"attach a computer"})),
        reply(&json!({"type":"message","role":"assistant",
            "content":[{"type":"output_text","text":"Start the hub first"}]})),
    ]);
    let output = support::binary()
        .current_dir(root.path())
        .env("PSYCHE_HOME", root.path().join("home"))
        .env("PSYCHE_PRESET", "coding")
        .env("PSYCHE_FORMAT", "openai-responses")
        .env("ICARUS_BASE_URL", gateway.base_url())
        .env("ICARUS_API_KEY", "fixture-only")
        .args(["run", "--mode", "plan", "--engines", "none"])
        .args(["--model", "fixture", "How do I add a computer?"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let requests = gateway.requests();
    assert_eq!(requests.len(), 5);
    for later in &requests[1..] {
        assert_eq!(later["tools"], requests[0]["tools"]);
        assert_eq!(later["instructions"], requests[0]["instructions"]);
        assert_eq!(later["input"][0], requests[0]["input"][0]);
    }
    let tools = requests[0]["tools"].as_array().unwrap();
    let [tool] = tools
        .iter()
        .filter(|tool| tool["name"] == "product_guide")
        .collect::<Vec<_>>()[..]
    else {
        panic!("{tools:?}");
    };
    let size = tool["description"].as_str().unwrap().len() + tool["parameters"].to_string().len();
    assert!(size <= 600, "{size}");

    // The model reads what `psyche guide` prints, whole.
    let outputs: Vec<_> = requests[4]["input"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["type"] == "function_call_output")
        .map(|item| item["output"].as_str().unwrap())
        .collect();
    let printed = [
        &["guide"][..],
        &["guide", "fleet"],
        &["guide", "commands"],
        &["guide", "--search", "attach a computer"],
    ];
    assert_eq!(outputs.len(), printed.len());
    for (output, args) in outputs.iter().zip(printed) {
        let shown = support::binary().args(args).output().unwrap();
        assert!(shown.status.success());
        let shown = String::from_utf8(shown.stdout).unwrap();
        assert!(output.contains(shown.trim_end()), "{args:?}: {output}");
    }
}

#[test]
fn the_command_names_the_topics_when_it_does_not_know_one() {
    for (args, said) in [
        (&["guide", "ropes"][..], "fleet/setup"),
        (&["guide", "fleet", "setup"], "psyche guide [TOPIC]"),
    ] {
        let output = support::binary().args(args).output().unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        assert!(String::from_utf8_lossy(&output.stderr).contains(said));
    }
}
