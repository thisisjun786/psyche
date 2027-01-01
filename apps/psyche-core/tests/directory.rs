// SPDX-License-Identifier: AGPL-3.0-only
//! The model proposes who is who, and only `psyche directory` says so.
mod support;

use serde_json::{Value, json};
use std::{path::Path, process::Command};
use support::Gateway;

fn reply(item: &Value) -> String {
    let event = json!({"type":"response.completed","response":{"output":[item]}});
    format!("data: {event}\n\n")
}

fn call(args: &Value) -> String {
    reply(
        &json!({"type":"function_call","call_id":"call","name":"directory",
        "arguments":args.to_string()}),
    )
}

fn done() -> String {
    reply(&json!({"type":"message","role":"assistant",
        "content":[{"type":"output_text","text":"Done."}]}))
}

fn command(root: &Path) -> Command {
    let mut command = support::binary();
    command
        .current_dir(root)
        .env("PSYCHE_HOME", root.join("home"))
        .env("PSYCHE_ENGINES", "none");
    command
}

fn directory(root: &Path, args: &[&str]) -> Result<Vec<Value>, String> {
    let out = command(root).arg("directory").args(args).output().unwrap();
    if !out.status.success() {
        return Err(String::from_utf8(out.stderr).unwrap());
    }
    let lines = String::from_utf8(out.stdout).unwrap();
    let lines = lines
        .lines()
        .map(|line| serde_json::from_str(line).unwrap());
    Ok(lines.collect())
}

/// What the model is told after it calls the tool with these arguments.
fn told(root: &Path, session: &str, args: &Value) -> String {
    let gateway = Gateway::new(vec![call(args), done()]);
    let out = command(root)
        .env("PSYCHE_FORMAT", "openai-responses")
        .env("ICARUS_BASE_URL", gateway.base_url())
        .env("ICARUS_API_KEY", "local")
        .args(["run", "--model", "fixture", "--session", session, "Who?"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let sent = gateway.requests().pop().unwrap();
    let output = sent["input"].as_array().unwrap().iter();
    let mut output = output.filter(|item| item["type"] == "function_call_output");
    output.next_back().unwrap()["output"]
        .as_str()
        .unwrap()
        .into()
}

#[test]
fn a_proposed_link_counts_once_the_person_confirms_it() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let link = json!({"propose":{"kind":"person","name":"Nia",
        "accounts":["slack:U1","mail:nia@example.com"],"why":"Both sign as Nia from Oslo."}});
    let answer = told(root, "one", &link);
    assert!(answer.contains("psyche directory confirm 1"), "{answer}");
    let listed = directory(root, &[]).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(
        listed[0]["proposal"], 1,
        "a proposal is no entry: {listed:?}"
    );
    let found = told(root, "two", &json!({"find":"nia"}));
    assert!(found.contains(r#""found":0"#), "{found}");

    let nia = directory(root, &["confirm", "1"]).unwrap().remove(0);
    let id = nia["entry"].to_string();
    assert_eq!(nia["accounts"], json!(["mail:nia@example.com", "slack:U1"]));
    let found = told(root, "two", &json!({"find":"slack:U1"}));
    assert!(found.contains("mail:nia@example.com"), "{found}");

    let crew = directory(root, &["add", "team", "Crew", "slack:T1"]).unwrap();
    assert_eq!(crew[0]["kind"], "team");
    let twice = directory(root, &["add", "person", "Sam", "slack:U1"]).unwrap_err();
    assert!(twice.contains(&format!("entry {id} has one")), "{twice}");
    assert!(directory(root, &["confirm", "1"]).is_err());

    let niall = ["split", &id, "Niall", "mail:nia@example.com"];
    let niall = directory(root, &niall).unwrap();
    assert_eq!(niall[0]["accounts"], json!(["mail:nia@example.com"]));
    let names: Vec<_> = directory(root, &["list"]).unwrap();
    let names: Vec<_> = names.iter().map(|e| e["name"].clone()).collect();
    assert_eq!(names, ["Nia", "Crew", "Niall"]);
}
