// SPDX-License-Identifier: AGPL-3.0-only
//! The `psyche` program on a ChatGPT subscription, with a scripted `codex`
//! client. No account, credential or provider is involved.
#![cfg(unix)]
#[allow(dead_code)]
mod support;

use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Output},
};
use support::ahead::{RESET, date};

const KEY: &str = "another-provider-credential";

struct Setup {
    root: tempfile::TempDir,
}

impl Setup {
    fn new(accounts: Value) -> Self {
        let root = tempfile::tempdir().unwrap();
        let client = root.path().join("client");
        fs::create_dir(root.path().join("work")).unwrap();
        for name in ["first", "second"] {
            let folder = root.path().join("accounts").join(name);
            fs::create_dir_all(&folder).unwrap();
            fs::write(folder.join("auth.json"), "{}").unwrap();
        }
        fs::create_dir(&client).unwrap();
        let note = format!("The key is {KEY}.");
        fs::write(root.path().join("work/note.txt"), note).unwrap();
        let script = json!({"accounts":accounts}).to_string();
        fs::write(client.join("script.json"), script).unwrap();
        let fixture = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../crates/model/tests/fixtures/codex_cli.py"
        );
        let program = client.join("codex");
        let folder = client.display();
        let text = format!("#!/bin/sh\nexec python3 -I '{fixture}' '{folder}' \"$@\"\n");
        fs::write(&program, text).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
        Self { root }
    }

    fn path(&self) -> &Path {
        self.root.path()
    }

    fn command(&self) -> Command {
        let folder = |name: &str| self.path().join("accounts").join(name);
        let mut command = support::binary();
        command
            .current_dir(self.path().join("work"))
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("TZ", "UTC0")
            .env("PSYCHE_HOME", self.path().join("home"))
            .env("PSYCHE_ENGINES", "none")
            .env("PSYCHE_GATEWAY", "codex-subscription")
            .env("PSYCHE_CODEX_CLI", self.path().join("client/codex"))
            .env("OPENAI_API_KEY", "paid-key-marker")
            .env(
                "PSYCHE_SUBSCRIPTIONS",
                json!({"codex":{"order":["work-label","home-label"],"accounts":[
                    {"account":"work-label","config_dir":folder("first")},
                    {"account":"home-label","config_dir":folder("second")}
                ]}})
                .to_string(),
            )
            // Another provider's key, which must stay hidden here too.
            .env("PSYCHE_KEY_OTHER", KEY)
            .env(
                "PSYCHE_CALL_KINDS",
                json!({"extract":{"model":"small","endpoint":{"url":"https://other.invalid",
                    "wire_format":"openai-chat","api_key_env":"PSYCHE_KEY_OTHER"}}})
                .to_string(),
            );
        command
    }

    fn run(&self, session: &str) -> Output {
        self.command()
            .args(["run", "--model", "gpt-6.2-sol", "--session", session])
            .arg("Look at the note.")
            .output()
            .unwrap()
    }

    fn log(&self, kind: &str) -> Vec<Value> {
        fs::read_to_string(self.path().join("client/log.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|entry| entry["kind"] == kind)
            .collect()
    }
}

fn streams(output: &Output) -> (String, String) {
    let read = |bytes: &[u8]| String::from_utf8(bytes.to_vec()).unwrap();
    (read(&output.stdout), read(&output.stderr))
}

fn limited() -> Value {
    json!({"error":"usageLimitExceeded","limits":{"limitId":"codex","primary":
        {"usedPercent":100,"windowDurationMins":300,"resetsAt":*RESET}}})
}

#[test]
fn psyche_checks_and_records_every_tool_call() {
    let setup = Setup::new(json!({"first":{"replies":[
        {"helper":true,"calls":[
            ["r1", "read", r#"{"path":"note.txt"}"#],
            ["s1", "shell", r#"{"command":"touch made-by-shell"}"#]
        ]},
        {"text":"ALL DONE"}
    ]}}));
    let output = setup.run("tools");
    let (stdout, stderr) = streams(&output);
    // Six reports the refused shell call.
    assert_eq!(output.status.code(), Some(6), "{stderr}");
    assert!(stdout.contains("ALL DONE"));
    assert!(!setup.path().join("work/made-by-shell").exists());

    // The whole tool turn used one client, which received Psyche's results.
    assert_eq!(setup.log("home").len(), 1);
    let sent = setup.log("request");
    assert_eq!(sent.len(), 2);
    let results: Vec<_> = sent[1]["history"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["type"] == "function_call_output")
        .collect();
    assert_eq!(results.len(), 2);
    let read = results.iter().find(|r| r["call_id"] == "r1").unwrap();
    assert!(
        read["output"]
            .as_str()
            .unwrap()
            .contains(&format!("The key is {KEY}"))
    );
    let log = fs::read_to_string(setup.path().join("client/log.jsonl")).unwrap();
    assert!(!log.contains("paid-key-marker"));

    // The client's own helper ends with it.
    let helper = setup.log("helper")[0]["helper"].to_string();
    let found = Command::new("ps").args(["-p", &helper]).output().unwrap();
    assert!(!found.status.success(), "{found:?}");
}

#[test]
fn a_limit_moves_to_the_next_account_and_then_stops_with_a_plain_reason() {
    let setup = Setup::new(json!({
        "first":{"replies":[limited()]},
        "second":{"replies":[{"text":"FROM HOME"}, limited()]}
    }));
    let output = setup.run("moved");
    let (stdout, stderr) = streams(&output);
    assert!(output.status.success(), "{stderr}");
    assert!(stdout.contains("FROM HOME"));
    for _ in 0..2 {
        let output = setup.run("stopped");
        let (_, stderr) = streams(&output);
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        let reset = format!("First reset: {} 00:00", date(*RESET));
        assert!(stderr.contains(&reset), "{stderr}");
        assert!(!stderr.contains("example.invalid"));
        // A later process remembers the limit and asks nobody.
        assert_eq!(setup.log("request").len(), 3);
    }
    let output = setup.command().arg("accounts").output().unwrap();
    let (shown, _) = streams(&output);
    let lines: Vec<_> = shown.lines().collect();
    assert_eq!(lines.len(), 2, "{shown}");
    let reset = format!("codex  work-label  limit reached, resets {}", date(*RESET));
    assert!(lines[0].starts_with(&reset));
}

#[test]
fn login_shows_a_device_code_for_one_listed_account() {
    let setup = Setup::new(json!({}));
    let login = |args: &[&str]| setup.command().arg("login").args(args).output().unwrap();
    assert!(login(&["codex", "home-label"]).status.success());
    let launch = setup.log("launch").pop().unwrap();
    assert_eq!(launch["account"], "second");
    let args = launch["args"].as_array().unwrap();
    assert_eq!(args[..2], ["login", "--device-auth"]);
}
