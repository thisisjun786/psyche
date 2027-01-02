// SPDX-License-Identifier: AGPL-3.0-only
//! The model proposes who is who, and only `psyche directory` says so.
mod support;

use psys_outlets::commit::{Claimed, Commit, Committed, Proposal, Step, StepKey};
use psys_runtime::drive::seat::FileSeat;
use psys_session_journal::Sessions;
use psys_types::{At, Json, Owner, SourceRef};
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
    conclude(root);

    let crew = directory(root, &["add", "team", "Crew", "slack:T1"]).unwrap();
    assert_eq!(crew[0]["kind"], "team");
    let twice = directory(root, &["add", "person", "Sam", "slack:U1"]).unwrap_err();
    assert!(twice.contains(&format!("entry {id} has one")), "{twice}");
    assert!(directory(root, &["confirm", "1"]).is_err());

    let niall = ["split", &id, "Niall", "mail:nia@example.com"];
    let niall = directory(root, &niall).unwrap();
    assert_eq!(niall[0]["accounts"], json!(["mail:nia@example.com"]));
    assert_eq!(niall[0]["withdrawn_conclusions"], 1);
    let names: Vec<_> = directory(root, &["list"]).unwrap();
    let names: Vec<_> = names.iter().map(|e| e["name"].clone()).collect();
    assert_eq!(names, ["Nia", "Crew", "Niall"]);
}

/// Conclude something from the lookup that told of the link, and from nothing.
fn conclude(root: &Path) {
    let owner = Owner::new("psyche", "local", "core").unwrap();
    let sessions = root.join("home/sessions");
    let told = Sessions::at(&sessions).told(&owner);
    let lines: Vec<_> = told.into_keys().collect();
    assert_eq!(lines.len(), 1, "only the second lookup found an entry");
    let (id, revision) = (lines[0].clone(), 1);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let seat = FileSeat::open(sessions.join("engines.json")).unwrap();
        seat.start("completion").await.unwrap();
        for (key, made_from) in [("told", vec![SourceRef { id, revision }]), ("own", vec![])] {
            let step = Step {
                engine: "completion".into(),
                owner: owner.clone(),
                key: StepKey(key.into()),
                basis: vec![],
                seen: None,
            };
            let claimed = seat.claim(step, At(1), 1000, 1).await.unwrap();
            let Claimed::Yours(claim) = claimed else {
                panic!("the step is free");
            };
            let row = Proposal {
                kind: "note".into(),
                at: At(1),
                body: Json("{}".into()),
                made_from,
            };
            let written = seat.commit(claim, vec![row]).await.unwrap();
            assert!(matches!(written, Committed::Written(_)));
        }
    });
}

/// A database of its own on the test server.
fn database(name: &str) -> String {
    let admin = std::env::var("PSYCHE_RECOVERY_TEST_URL").unwrap();
    let (mut config, name) = (admin.clone(), format!("{name}_{}", std::process::id()));
    sql(&admin, &format!("CREATE DATABASE {name}"));
    config.push_str(&format!(" dbname={name}"));
    config
}

fn sql(config: &str, text: &str) -> Vec<Vec<Option<String>>> {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let (client, connection) = tokio_postgres::connect(config, tokio_postgres::NoTls)
            .await
            .unwrap();
        tokio::spawn(connection);
        let rows = client.simple_query(text).await.unwrap();
        rows.iter()
            .filter_map(|row| match row {
                tokio_postgres::SimpleQueryMessage::Row(row) => Some(
                    (0..row.len())
                        .map(|i| row.get(i).map(str::to_owned))
                        .collect(),
                ),
                _ => None,
            })
            .collect()
    })
}

#[test]
#[ignore = "requires an isolated PostgreSQL test server"]
fn a_conversation_and_the_directory_stay_when_every_view_is_dropped() {
    let config = database("directory");
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let psyche = |args: &[&str]| {
        let gateway = Gateway::new(vec![done()]);
        let out = command(root)
            .env("PSYCHE_SEAT_STORAGE", "")
            .env("PSYCHE_SEAT_POSTGRES", &config)
            .env("PSYCHE_ENGINES", "moirai")
            .env("PSYCHE_FORMAT", "openai-responses")
            .env("ICARUS_BASE_URL", gateway.base_url())
            .env("ICARUS_API_KEY", "local")
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let said = String::from_utf8(out.stdout).unwrap();
        (said, gateway.requests())
    };
    let ask = |words| ["run", "--model", "fixture", "--session", "talk", words];
    psyche(&ask("The ferry leaves at nine."));
    let added = ["directory", "add", "organization", "Harbor", "slack:T1"];
    psyche(&added);
    let listed = psyche(&["directory"]).0;
    assert!(listed.contains("Harbor"));

    let words =
        "SELECT count(*) FROM psyche_session.lines WHERE body LIKE '%ferry leaves at nine%'";
    let kept = sql(&config, words);
    assert_ne!(kept, [[Some("0".to_owned())]]);
    let mut files = vec![root.join("home/sessions")];
    while let Some(path) = files.pop() {
        if path.is_dir() {
            files.extend(std::fs::read_dir(&path).unwrap().map(|e| e.unwrap().path()));
        } else {
            assert!(
                path.extension().is_none_or(|end| end != "jsonl"),
                "{}",
                path.display()
            );
        }
    }

    for view in ["psyche_atropos", "psyche_lachesis", "psyche_clotho"] {
        sql(&config, &format!("DROP SCHEMA IF EXISTS {view} CASCADE"));
    }
    assert_eq!(psyche(&["directory"]).0, listed);
    // The conversation goes on with the same words.
    let (_, sent) = psyche(&ask("When was that?"));
    assert!(sent[0].to_string().contains("The ferry leaves at nine."));
    assert_eq!(sql(&config, words), kept);
}
