// SPDX-License-Identifier: AGPL-3.0-only
//! A folder that stays in files without anybody's wish says so where the person looks. A
//! full screen and a messenger hide stderr, so the open conversation carries the notice.
#![cfg(unix)]

#[allow(dead_code)]
mod support;

use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt as _,
    path::Path,
    process::{Command, Stdio},
};
use support::Gateway;

fn command(root: &Path, mode: &str) -> Command {
    let mut command = support::binary();
    command
        .current_dir(root)
        .env("PSYCHE_HOME", root.join("home"))
        .env("PSYCHE_SEAT_STORAGE", "")
        .env("PSYCHE_ENGINES", "none")
        .env("PSYCHE_FORMAT", "openai-responses")
        .env("ICARUS_API_KEY", "local")
        .args([mode, "--model", "fixture", "--session", "case"])
        .stdin(Stdio::null());
    command
}

/// What a client of a newly opened conversation hears, and the whole of stderr.
fn open(mut command: Command) -> (Vec<Value>, String) {
    let output = command
        .env("ICARUS_BASE_URL", "http://127.0.0.1:9")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let events = String::from_utf8(output.stdout).unwrap();
    let events = events
        .lines()
        .map(|line| serde_json::from_str(line).unwrap());
    (events.collect(), String::from_utf8(output.stderr).unwrap())
}

fn notices(events: &[Value]) -> Vec<&str> {
    let notices = events.iter().filter(|e| e["type"] == "privacy_notice");
    notices.map(|e| e["scope"].as_str().unwrap()).collect()
}

#[test]
fn a_folder_that_begins_without_a_database_says_so_once_in_the_conversation() {
    let root = tempfile::tempdir().unwrap();
    let (events, wrong) = open(command(root.path(), "rpc"));
    assert_eq!(events[0]["type"], "ready");
    let [notice] = notices(&events)[..] else {
        panic!("{events:?}")
    };
    assert!(notice.contains("has no PostgreSQL"), "{notice}");
    assert!(!wrong.contains("PostgreSQL"), "said twice: {wrong}");
    // It was said when the folder began.
    let (events, _) = open(command(root.path(), "rpc"));
    assert!(notices(&events).is_empty(), "{events:?}");
    // Whoever asks for files needs no notice.
    let other = tempfile::tempdir().unwrap();
    let mut asked = command(other.path(), "rpc");
    asked.env("PSYCHE_SEAT_STORAGE", "file");
    let (events, _) = open(asked);
    assert!(notices(&events).is_empty(), "{events:?}");
}

#[test]
fn a_database_that_does_not_start_is_reported_in_every_conversation_it_affects() {
    let root = tempfile::tempdir().unwrap();
    let programs = root.path().join("programs");
    fs::create_dir_all(programs.join("bin")).unwrap();
    for name in ["postgres", "initdb", "pg_ctl"] {
        let program = programs.join("bin").join(name);
        fs::write(&program, "#!/bin/sh\nexit 1\n").unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    }
    for _ in 0..2 {
        let mut broken = command(root.path(), "rpc");
        broken.env("PSYCHE_POSTGRES_PROGRAMS", &programs);
        let (events, wrong) = open(broken);
        let [notice] = notices(&events)[..] else {
            panic!("{events:?} {wrong}")
        };
        assert!(
            notice.contains("PostgreSQL cannot be used now")
                && notice.contains("moves at a later start"),
            "{notice}"
        );
        assert!(!wrong.contains("cannot be used now"), "{wrong}");
    }
}

#[test]
fn a_single_question_keeps_the_notice_out_of_its_answer() {
    let root = tempfile::tempdir().unwrap();
    let event = json!({"type":"response.completed","response":{"output":[
        {"type":"message","role":"assistant","content":[{"type":"output_text","text":"DONE"}]}
    ]}});
    let gateway = Gateway::new(vec![format!("data: {event}\n\n")]);
    let output = command(root.path(), "run")
        .env("ICARUS_BASE_URL", gateway.base_url())
        .arg("Hello")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "DONE\n");
    let said = String::from_utf8(output.stderr).unwrap();
    assert_eq!(said.matches("has no PostgreSQL").count(), 1, "{said}");
}
