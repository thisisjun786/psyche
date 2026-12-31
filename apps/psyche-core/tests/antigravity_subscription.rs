// SPDX-License-Identifier: AGPL-3.0-only
//! The `psyche` program on an Antigravity subscription, with a scripted
//! official client. No account, credential or provider is involved.
#![cfg(unix)]
#[allow(dead_code)]
mod support;

use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf, process::Command};

struct Setup {
    root: tempfile::TempDir,
}

impl Setup {
    fn new(accounts: Value) -> Self {
        let root = tempfile::tempdir().unwrap();
        let path = root.path();
        fs::create_dir(path.join("work")).unwrap();
        fs::write(path.join("work/note.txt"), "The note says hello.").unwrap();
        fs::write(path.join("script.json"), accounts.to_string()).unwrap();
        let fixture = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../crates/model/tests/fixtures/agy_cli.py"
        );
        let program = path.join("agy");
        let folder = path.display();
        let text = format!("#!/bin/sh\nexec python3 -I '{fixture}' '{folder}' \"$@\"\n");
        fs::write(&program, text).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
        Self { root }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    fn command(&self) -> Command {
        let accounts = ["first", "second"]
            .map(|name| json!({"account":format!("{name}-label"), "config_dir":self.path(name)}));
        let mut command = support::binary();
        command
            .current_dir(self.path("work"))
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("TZ", "UTC0")
            .env("PSYCHE_HOME", self.path("home"))
            .env("PSYCHE_ENGINES", "none")
            .env("PSYCHE_GATEWAY", "antigravity-subscription")
            .env("PSYCHE_ANTIGRAVITY_BIN", self.path("agy"))
            // A paid key on this computer must never be used.
            .env("GEMINI_API_KEY", "paid-key-marker")
            .env(
                "PSYCHE_SUBSCRIPTIONS",
                json!({"antigravity": accounts}).to_string(),
            );
        command
    }

    fn log(&self, kind: &str) -> Vec<Value> {
        fs::read_to_string(self.path("log.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|entry| entry["kind"] == kind)
            .collect()
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

#[test]
fn psyche_runs_the_tool_and_the_same_client_reads_its_recorded_result() {
    let replies = json!([
        {"calls": [["mcp_psyche_read", "{\"path\":\"note.txt\"}"]]},
        {"text": ["The note greets you."]}
    ]);
    let setup = Setup::new(json!({"first": {"replies": replies}, "second": {}}));
    let mut run = setup.command();
    let run = run.args(["run", "--model", "gemini-4-neon", "--effort", "high"]);
    let output = run.arg("Look at the note.").output().unwrap();
    let stderr = text(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(text(&output.stdout).contains("The note greets you."));
    let results = setup.log("result");
    assert_eq!(results.len(), 1);
    assert!(results[0]["result"].to_string().contains("says hello"));
    let launches = setup.log("launch");
    let serving: Vec<_> = launches
        .iter()
        .filter(|launch| launch["pid"] == results[0]["pid"])
        .collect();
    assert_eq!(serving.len(), 1);
    let asked = setup.log("request");
    assert!(asked.iter().all(|sent| sent["pid"] == results[0]["pid"]));
    for launch in &launches {
        assert!(!launch.to_string().contains("paid-key-marker"));
        // Nothing waits here. All of it is gone once Psyche has exited.
        assert!(!PathBuf::from(launch["cwd"].as_str().unwrap()).exists());
    }
}

#[test]
fn signing_in_runs_the_official_client_for_the_named_account() {
    let setup = Setup::new(json!({}));
    let login = |args: &[&str]| {
        let mut command = setup.command();
        let output = command.args(["login", "antigravity"]).args(args).output();
        output.unwrap().status.code()
    };
    assert_eq!(login(&["second-label"]), Some(0));
    let folder = setup.path("second");
    let expected = json!(["acp", "--gemini-dir", folder, "--login"]);
    assert_eq!(setup.log("launch")[0]["args"], expected);
    assert_eq!(login(&["other"]), Some(2));
    assert_eq!(login(&["--device"]), Some(2));
    assert_eq!(setup.log("launch").len(), 1);

    let accounts = setup.command().arg("accounts").output().unwrap();
    let shown = text(&accounts.stdout);
    let expected = [
        "antigravity  first-label  ready; active",
        "antigravity  second-label  ready",
    ];
    assert_eq!(shown.lines().collect::<Vec<_>>(), expected);

    let missing = setup
        .command()
        .env("PSYCHE_ANTIGRAVITY_BIN", setup.path("missing"))
        .args(["login", "antigravity"])
        .output()
        .unwrap();
    assert!(text(&missing.stderr).contains("PSYCHE_ANTIGRAVITY_BIN"));
}
