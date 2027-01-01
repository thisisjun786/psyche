// SPDX-License-Identifier: AGPL-3.0-only
//! The `psyche` program on a Grok subscription, with a scripted official
//! client. No account, credential or provider is involved.
#![cfg(unix)]
#[allow(dead_code)]
mod support;

use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};
use support::ahead::{RESET, date};

struct Setup {
    root: tempfile::TempDir,
}

fn account(replies: Value) -> Value {
    json!({"replies":replies, "billing":{"config":{"creditUsagePercent":10,
        "currentPeriod":{"type":"USAGE_PERIOD_TYPE_WEEKLY","end":format!("{}T00:00:00Z", date(*RESET))}}}})
}

impl Setup {
    fn new(accounts: Value) -> Self {
        let root = tempfile::tempdir().unwrap();
        let path = root.path();
        fs::create_dir(path.join("work")).unwrap();
        fs::write(path.join("work/note.txt"), "The note says hello.").unwrap();
        for name in accounts.as_object().unwrap().keys() {
            fs::create_dir(path.join(name)).unwrap();
            fs::write(path.join(name).join("auth.json"), "fake").unwrap();
        }
        fs::write(path.join("script.json"), accounts.to_string()).unwrap();
        let fixture = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../crates/model/tests/fixtures/grok_cli.py"
        );
        let program = path.join("grok");
        let folder = path.display();
        let text = format!("#!/bin/sh\nexec python3 -I '{fixture}' '{folder}' \"$@\"\n");
        fs::write(&program, text).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
        Self { root }
    }

    fn command(&self) -> Command {
        let folder = |name: &str| self.root.path().join(name);
        let accounts = ["first", "second"]
            .map(|name| json!({"account":format!("{name}-label"), "config_dir":folder(name)}));
        let mut command = support::binary();
        command
            .current_dir(folder("work"))
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("TZ", "UTC0")
            .env("PSYCHE_HOME", folder("home"))
            .env("PSYCHE_ENGINES", "none")
            .env("PSYCHE_GATEWAY", "grok-subscription")
            .env("PSYCHE_GROK_CLI", folder("grok"))
            // A paid key on this computer must never be used.
            .env("XAI_API_KEY", "paid-key-marker")
            .env(
                "PSYCHE_SUBSCRIPTIONS",
                json!({"grok":{"accounts":accounts,"pin":"first-label"}}).to_string(),
            );
        command
    }

    fn run(&self, session: &str) -> Output {
        self.command()
            .args(["run", "--model", "grok-4", "--session", session])
            .arg("Look at the note.")
            .output()
            .unwrap()
    }

    fn launches(&self) -> Vec<Value> {
        self.log("launch")
    }

    fn log(&self, kind: &str) -> Vec<Value> {
        fs::read_to_string(self.root.path().join("log.jsonl"))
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
fn psyche_runs_the_tool_and_grok_reads_its_recorded_result() {
    let step = |answer: &str, calls: Value| json!({"end":{"structuredOutput":{"answer":answer,"calls":calls}}});
    let calls = json!([{"name":"read","arguments":"{\"path\":\"note.txt\"}"}]);
    let replies = json!([step("", calls), step("The note greets you.", json!([]))]);
    let setup = Setup::new(json!({"first":account(replies), "second":account(json!([]))}));
    let output = setup.run("tools");
    let stderr = text(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(text(&output.stdout).contains("The note greets you."));
    let launches = setup.launches();
    assert_eq!(launches.len(), 2);
    assert!(!launches[0]["blocks"].to_string().contains("says hello"));
    assert!(launches[1]["blocks"].to_string().contains("says hello"));
    for launch in &launches {
        assert_eq!(launch["account"], "first");
        assert!(!launch.to_string().contains("paid-key-marker"));
    }
}

#[test]
fn a_run_stops_after_the_last_account_and_names_the_reset() {
    let spent = json!([{"error":"spending-limit marker"}]);
    let setup = Setup::new(json!({"first":account(spent.clone()), "second":account(spent)}));
    let output = setup.run("stopped");
    assert!(!output.status.success());
    let stderr = text(&output.stderr);
    assert!(stderr.contains("has reached its limit"), "{stderr}");
    assert!(stderr.contains(&date(*RESET)) && !stderr.contains("marker"));
    assert_eq!(setup.launches().len(), 2);
    let accounts = setup.command().arg("accounts").output().unwrap();
    let shown = text(&accounts.stdout);
    assert_eq!(shown.lines().count(), 2, "{shown}");
    assert!(
        shown
            .lines()
            .all(|line| line.starts_with("grok  ") && line.contains("limit reached"))
    );
}

#[test]
fn the_direct_route_names_what_it_needs_before_a_session_opens() {
    let setup = Setup::new(json!({}));
    // The client ID is all it needs. The next thing missing is the sign-in.
    let registered = r#"{"client_id":"ours"}"#;
    for (registration, code) in [(None, 3), (Some(registered), 1)] {
        let mut command = setup.command();
        command
            .env("PSYCHE_GATEWAY", "grok-direct-subscription")
            .env_remove("PSYCHE_SUBSCRIPTIONS");
        if let Some(registration) = registration {
            command.env("PSYCHE_GROK_OAUTH", registration);
        }
        let output = command
            .args(["run", "--model", "grok-4", "Hello"])
            .output()
            .unwrap();
        let stderr = text(&output.stderr);
        assert_eq!(output.status.code(), Some(code), "{stderr}");
        assert_eq!(stderr.contains("PSYCHE_GROK_OAUTH"), code == 3, "{stderr}");
        if code == 3 {
            assert!(!setup.root.path().join("home/sessions").exists());
        } else {
            assert!(stderr.contains("sign"), "{stderr}");
        }
    }
    let login = |args: &[&str]| setup.command().arg("login").args(args).output().unwrap();
    assert_eq!(login(&["grok-direct"]).status.code(), Some(3));
    assert_eq!(login(&["grok", "--device"]).status.code(), Some(2));
}

#[test]
fn an_interrupted_run_exits_after_the_client_saved_its_sign_in_and_ended() {
    let setup = Setup::new(json!({"first":account(json!([{"text":["partial"],"hang":true}]))}));
    let mut run = setup
        .command()
        .args(["run", "--model", "grok-4", "--session", "stop", "Hello"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while setup.log("hanging").is_empty() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    }
    let kill = |args: &[&str]| {
        let done = Command::new("kill")
            .args(args)
            .stderr(Stdio::null())
            .status();
        done.unwrap().success()
    };
    assert!(kill(&["-INT", &run.id().to_string()]));
    run.wait().unwrap();
    // Nothing waits here. All of it must be done once Psyche has exited.
    assert_eq!(setup.log("saved").len(), 1);
    for pid in setup.log("hanging")[0]["pids"].as_array().unwrap() {
        assert!(!kill(&["-0", &pid.to_string()]));
    }
    let scratch = setup.launches()[0]["scratch"].clone();
    assert!(!std::path::Path::new(scratch.as_str().unwrap()).exists());
}
