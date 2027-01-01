// SPDX-License-Identifier: AGPL-3.0-only
//! A child on a provider that is not the parent's, through the real program.
use super::files::{KEY, answer, binary, call, catalog};
use crate::support::Gateway;
use psys_types::Format;
use serde_json::{Value, json};
use std::{fs, path::Path, process::Command};

const OTHER_KEY: &str = "k3Vt8W1s";

/// The parent speaks Responses on the shared address. Background work has a
/// Messages connection of its own, which a child can ask for.
fn command(root: &Path, parent: &Gateway, other: &Gateway) -> Command {
    let work = root.join("work");
    fs::create_dir_all(&work).unwrap();
    let endpoint = json!({
        "url": other.base_url().trim_end_matches("/v1"),
        "wire_format": "anthropic-messages",
        "api_key_env": "PSYCHE_KEY_OTHER",
    });
    let mut command = binary();
    command
        .current_dir(work)
        .env("PSYCHE_HOME", root)
        .env("ICARUS_BASE_URL", parent.base_url())
        .env("ICARUS_API_KEY", KEY)
        .env("PSYCHE_FORMAT", Format::Responses.name())
        .env("PSYCHE_KEY_OTHER", OTHER_KEY)
        .env(
            "PSYCHE_CALL_KINDS",
            json!({"background":{"model":"far","endpoint":endpoint}}).to_string(),
        )
        .args(["run", "--model", "near", "--session", "parent"])
        .args(["--engines", "none", "--allow", "all"]);
    command
}

fn about(request: &Value) -> String {
    let tools = request["tools"].as_array().unwrap();
    let delegate = tools.iter().find(|tool| tool["name"] == "delegate");
    delegate.unwrap()["description"].as_str().unwrap().into()
}

/// What the list calls the other connection.
fn other(about: &str) -> &str {
    let name = about.lines().last().unwrap().strip_suffix(": far").unwrap();
    assert!(name.starts_with("other-"), "{name}");
    name
}

fn events(output: &std::process::Output) -> Vec<Value> {
    let text = std::str::from_utf8(&output.stdout).unwrap();
    text.lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn a_child_runs_and_goes_on_with_another_provider() {
    let root = tempfile::tempdir().unwrap();
    let mine = Format::Responses;
    let parent = Gateway::routed(4, {
        let mut asked = 0;
        move |bytes| {
            asked += 1;
            let text = String::from_utf8_lossy(bytes);
            Some(match asked {
                1 => {
                    let request: Value = serde_json::from_slice(bytes).unwrap();
                    let model = format!("{}/far", other(&about(&request)));
                    call(
                        mine,
                        "delegate",
                        json!({"name":"scout","task":"Look around","tools":["read"],"model":model,"effort":"high"}),
                    )
                }
                3 => {
                    let rest = text.split_once("[child session: ").unwrap().1;
                    let child = rest.split_once(']').unwrap().0;
                    call(
                        mine,
                        "delegate",
                        json!({"name":"scout","task":"And now","resume":child}),
                    )
                }
                _ => answer(mine, "parent done"),
            })
        }
    });
    let far = Gateway::new(vec![
        answer(Format::Messages, "far away"),
        answer(Format::Messages, "still far"),
    ]);
    let mut told = Vec::new();
    for words in ["Go", "Go on"] {
        let output = command(root.path(), &parent, &far)
            .args(["--jsonl", words])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        told.extend(events(&output));
    }

    let children = far.requests();
    assert_eq!(children.len(), 2);
    for child in &children {
        assert_eq!(child["model"], "far");
        assert_eq!(child["output_config"]["effort"], "high");
        assert_eq!(catalog(child), ["read"]);
    }
    assert!(children[1]["messages"].to_string().contains("far away"));
    let parents = parent.requests();
    assert_eq!(parents.len(), 4);
    assert!(parents.iter().all(|request| request["model"] == "near"));
    assert!(parents[1]["input"].to_string().contains("far away"));
    assert!(!parents[3].to_string().contains("model fallback"));

    // The choices stand in the tool and never change within a session.
    let text = about(&parents[0]);
    let list = "\nModels here: near. On other connections, as model or connection/model:\n";
    assert!(
        text.ends_with(&format!("{list}{}: far", other(&text))),
        "{text}"
    );
    assert!(parents.iter().all(|request| about(request) == text));
    assert!(!text.contains(OTHER_KEY) && !text.contains("127.0.0.1"));

    let started: Vec<_> = told
        .iter()
        .filter(|event| event["type"] == "child_started")
        .collect();
    assert_eq!(started.len(), 2);
    assert!(started.iter().all(|event| event["model"] == "far"));
}

#[test]
fn a_model_nobody_signed_in_for_runs_on_the_parents_and_says_so() {
    for (hint, note) in [
        (
            json!({"model":"claude-opus-5-6"}),
            "requested 'claude-opus-5-6' unavailable (provider not signed in); ran on 'near'",
        ),
        (
            json!({"model":"grok-4.6"}),
            "requested 'grok-4.6' unavailable (provider not signed in); ran on 'near'",
        ),
    ] {
        let root = tempfile::tempdir().unwrap();
        let format = Format::Responses;
        let mut task = json!({"name":"scout","task":"Look around","tools":["read"]});
        for (name, value) in hint.as_object().unwrap() {
            task[name] = value.clone();
        }
        let parent = Gateway::new(vec![
            call(format, "delegate", task),
            answer(format, "near by"),
            answer(format, "parent done"),
        ]);
        let far = Gateway::new(vec![]);
        let output = command(root.path(), &parent, &far)
            .args(["--jsonl", "Go"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let requests = parent.requests();
        assert_eq!(requests.len(), 3);
        assert_eq!(requests[1]["model"], "near");
        let input = requests[2]["input"].to_string();
        assert!(
            input.contains(&format!("[model fallback: {note}]")),
            "{input}"
        );
        assert!(far.requests().is_empty());
        let events = events(&output);
        let started = events.iter().find(|e| e["type"] == "child_started");
        assert!(started.unwrap().get("model").is_none());
    }
}

#[test]
fn a_model_or_effort_that_no_list_knows_goes_to_the_provider_as_named() {
    for (model, effort) in [("nobody", "low"), ("far", "ultra")] {
        let root = tempfile::tempdir().unwrap();
        let format = Format::Responses;
        let task = json!({"name":"scout","task":"Look around","tools":["read"],
            "model":model,"effort":effort});
        let mut near = vec![call(format, "delegate", task)];
        let mut away = vec![];
        if model == "far" {
            away.push(answer(Format::Messages, "far away"));
        } else {
            near.push(answer(format, "near by"));
        }
        near.push(answer(format, "parent done"));
        let parent = Gateway::new(near);
        let far = Gateway::new(away);
        let output = command(root.path(), &parent, &far)
            .args(["--jsonl", "Go"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let requests = parent.requests();
        let (child, setting) = if model == "far" {
            (far.requests().remove(0), "/output_config/effort")
        } else {
            (requests[1].clone(), "/reasoning/effort")
        };
        assert_eq!(child["model"], model);
        assert_eq!(child.pointer(setting), Some(&json!(effort)));
        let last = requests.last().unwrap()["input"].to_string();
        assert!(!last.contains("model fallback"), "{last}");
    }
}
