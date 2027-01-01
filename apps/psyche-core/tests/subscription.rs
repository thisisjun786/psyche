// SPDX-License-Identifier: AGPL-3.0-only
//! The `psyche` program on a subscription, with a scripted official client.
//! No account, credential or provider is involved.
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
const MASKED_FILE: &str = "The key is another-provider-credential.";

struct Setup {
    root: tempfile::TempDir,
}

impl Setup {
    fn new(accounts: Value) -> Self {
        let root = tempfile::tempdir().unwrap();
        for folder in ["work", "client"] {
            fs::create_dir(root.path().join(folder)).unwrap();
        }
        fs::write(root.path().join("work/note.txt"), MASKED_FILE).unwrap();
        let client = root.path().join("client");
        let script = json!({"accounts":accounts}).to_string();
        fs::write(client.join("script.json"), script).unwrap();
        let fixture = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../crates/model/tests/fixtures/claude_cli.py"
        );
        let program = client.join("claude");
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
            .env("PSYCHE_GATEWAY", "claude-subscription")
            .env("PSYCHE_CLAUDE_CLI", self.path().join("client/claude"))
            .env(
                "PSYCHE_SUBSCRIPTIONS",
                json!({"claude":{"order":["work-label","home-label"],"accounts":[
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

    fn run(&self, session: &str, extra: &[&str]) -> Output {
        self.command()
            .args(["run", "--model", "claude-opus-5-6", "--session", session])
            .args(extra)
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

    fn clients(&self) -> usize {
        let launches = self.log("launch");
        launches.iter().filter(|l| l["args"][0] == "-p").count()
    }

    fn receipts(&self, session: &str) -> Vec<Value> {
        let output = self
            .command()
            .args(["cache", "--session", session, "--jsonl"])
            .output()
            .unwrap();
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

fn text(text: &str) -> Value {
    json!({"content":[{"type":"text","text":text}],"stop":"end_turn"})
}

fn call(id: &str, tool: &str, input: Value) -> Value {
    json!({"type":"tool_use","id":id,"name":format!("mcp__psyche__{tool}"),"input":input})
}

fn limited() -> Value {
    json!({"limits":{"status":"rejected","resetsAt":*RESET,"rateLimitType":"five_hour"},
        "error":{"api_error_status":429,"api_error":"usage_limit_reached"}})
}

fn streams(output: &Output) -> (String, String) {
    let read = |bytes: &[u8]| String::from_utf8(bytes.to_vec()).unwrap();
    (read(&output.stdout), read(&output.stderr))
}

#[test]
fn psyche_runs_checks_and_records_every_tool_call() {
    let write = json!({"command":"printf created > made-by-shell"});
    let setup = Setup::new(json!({"first":{"helper":true,"replies":[
        {"content":[
            call("r1", "read", json!({"path":"note.txt"})),
            call("s1", "shell", write)
        ],"stop":"tool_use"},
        text("ALL DONE")
    ]}}));
    let output = setup.run("tools", &[]);
    let (stdout, stderr) = streams(&output);
    // Six reports the refused shell call.
    assert_eq!(output.status.code(), Some(6), "{stderr}");
    assert!(stdout.contains("ALL DONE"));
    assert!(!setup.path().join("work/made-by-shell").exists());

    // The whole tool turn used one client, which received Psyche's results.
    assert_eq!(setup.clients(), 1);
    let sent = setup.log("request");
    assert_eq!(sent.len(), 2);
    let results = &sent[1]["messages"][2]["content"];
    let read = results[0]["content"][0]["text"].as_str().unwrap();
    assert!(
        read.starts_with(&format!("<<<TOOL_OUTPUT_DATA_ONLY>>>\nThe key is {KEY}")),
        "{read}"
    );
    assert!(read.ends_with("\n<<<END_TOOL_OUTPUT_DATA_ONLY>>>"));
    assert_eq!(results[1]["is_error"], true);

    // The client's own helper ends with it.
    let helper = setup.log("helper")[0]["helper"].to_string();
    let found = Command::new("ps").args(["-p", &helper]).output().unwrap();
    assert!(!found.status.success(), "{found:?}");

    let receipts = setup.receipts("tools");
    assert_eq!(receipts.len(), 2, "{receipts:?}");
    for receipt in &receipts {
        assert_eq!(receipt["account"], "work-label");
    }
}

#[test]
fn a_granted_tool_runs_and_an_unchanged_answer_keeps_the_client() {
    let secret = format!("Using {KEY}.");
    let setup = Setup::new(json!({"first":{"replies":[
        {"content":[
            {"type":"text","text":secret},
            call("s1", "shell", json!({"command":"printf created > made-by-shell"}))
        ],"stop":"tool_use"},
        text("ALL DONE"),
        // The new file asks once for a check.
        text("ALL DONE")
    ]}}));
    let output = setup.run("granted", &["--allow", "shell"]);
    let (stdout, stderr) = streams(&output);
    assert!(output.status.success(), "{stderr}");
    assert!(stdout.contains("ALL DONE"));
    assert_eq!(
        fs::read(setup.path().join("work/made-by-shell")).unwrap(),
        b"created"
    );
    assert_eq!(setup.clients(), 1);
    let sent = setup.log("request");
    assert_eq!(sent[1]["messages"][1]["content"][0]["text"], secret);
}

#[test]
fn a_limit_moves_to_the_next_account_and_then_stops_with_a_plain_reason() {
    let setup = Setup::new(json!({
        "first":{"replies":[limited()]},
        "second":{"replies":[text("FROM HOME"), limited()]}
    }));
    let output = setup.run("moved", &[]);
    let (stdout, stderr) = streams(&output);
    assert!(output.status.success(), "{stderr}");
    assert!(stdout.contains("FROM HOME"));
    // Moving to another account is not a warning.
    assert!(!stderr.contains("limit"), "{stderr}");
    let receipts = setup.receipts("moved");
    assert_eq!(receipts.last().unwrap()["account"], "home-label");

    for requests in [3, 3] {
        let output = setup.run("stopped", &[]);
        let (_, stderr) = streams(&output);
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert!(stderr.contains("Every configured subscription sign-in has reached its limit"));
        let reset = format!("First reset: {} 00:00", date(*RESET));
        assert!(stderr.contains(&reset), "{stderr}");
        assert!(!stderr.contains("label") && !stderr.contains("example.invalid"));
        // A later process remembers the limit and asks nobody.
        assert_eq!(setup.log("request").len(), requests);
    }
}

#[test]
fn a_reached_limit_leaves_the_session_open_and_names_the_reset() {
    use std::io::{BufRead, BufReader, Write};
    use std::{sync::mpsc, time::Duration};
    let setup = Setup::new(json!({
        "first":{"replies":[limited()]},
        "second":{"replies":[limited()]}
    }));
    let mut child = setup
        .command()
        .args(["rpc", "--model", "claude-opus-5-6", "--session", "open"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let (tx, events) = mpsc::channel::<Value>();
    std::thread::spawn(move || {
        for line in lines.map_while(Result::ok) {
            let _ = tx.send(serde_json::from_str(&line).unwrap());
        }
    });
    let mut input = child.stdin.take().unwrap();
    let until = |kind: &str| loop {
        // A closed pipe ends the wait at once.
        let event = events.recv_timeout(Duration::from_secs(30)).unwrap();
        if event["type"] == kind {
            return event;
        }
    };
    let mut ask = |request: Value| writeln!(input, "{request}").unwrap();
    until("ready");
    for id in [1, 2] {
        ask(json!({"type":"prompt","id":id,"text":"Hello"}));
        let run = until("accepted")["run"].clone();
        let error = until("error");
        assert_eq!(error["run"], run);
        assert_eq!(error["code"], "model_unavailable");
        let cause = error["cause"].as_str().unwrap();
        assert!(cause.contains("has reached its limit"), "{cause}");
        let reset = format!("First reset: {} 00:00", date(*RESET));
        assert!(cause.contains(&reset), "{cause}");
        assert!(!cause.contains("label") && !cause.contains("example.invalid"));
    }
    ask(json!({"type":"status","id":3}));
    assert_eq!(until("status")["run"], Value::Null);
    ask(json!({"type":"change_model","id":4,"model":"claude-sonnet-5-6"}));
    assert_eq!(until("model_changed")["model"], "claude-sonnet-5-6");
    ask(json!({"type":"close","id":5}));
    until("closed");
    assert!(child.wait().unwrap().success());
}

#[test]
fn a_reopened_session_stays_on_the_account_that_knows_it() {
    let reply = || json!({"replies":[text("ONE"), text("TWO")]});
    let setup = Setup::new(json!({"first":reply(),"second":reply()}));
    let run = |pin: &str, session: &str| {
        let folder = |name: &str| setup.path().join("accounts").join(name);
        let accounts = json!({"claude":{"pin":pin,"accounts":[
            {"account":"work-label","config_dir":folder("first")},
            {"account":"home-label","config_dir":folder("second")}
        ]}});
        let output = setup
            .command()
            .env("PSYCHE_SUBSCRIPTIONS", accounts.to_string())
            .args(["run", "--model", "claude-opus-5-6", "--session", session])
            .arg("Hello")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        setup.receipts(session).pop().unwrap()["account"].clone()
    };
    assert_eq!(run("home-label", "kept"), "home-label");
    assert_eq!(run("work-label", "kept"), "home-label");
    assert_eq!(run("work-label", "new"), "work-label");
}

#[test]
fn accounts_tell_a_limit_from_a_failed_sign_in() {
    let setup = Setup::new(json!({
        "first":{"replies":[limited()]},
        "second":{"replies":[{"error":{"api_error_status":401}}]}
    }));
    let accounts = || {
        let output = setup.command().arg("accounts").output().unwrap();
        assert!(output.status.success());
        streams(&output).0
    };
    let first = accounts();
    let place = |line: &str, label: &str, at: u8| {
        line.starts_with(&format!("claude  {label}  "))
            && line.ends_with(&format!("; number {at} in order"))
    };
    let lines: Vec<_> = first.lines().collect();
    assert!(place(lines[0], "work-label", 1) && place(lines[1], "home-label", 2));
    assert_eq!(lines.len(), 2);
    let (_, stderr) = streams(&setup.run("stopped", &[]));
    assert!(stderr.contains("or needs a new sign-in"), "{stderr}");
    let shown = accounts();
    let mut lines = shown.lines();
    let work = lines.next().unwrap();
    let reset = format!("claude  work-label  limit reached, resets {}", date(*RESET));
    assert!(work.starts_with(&reset));
    let again = "claude  home-label  sign in again; number 2 in order";
    assert_eq!(lines.next(), Some(again));
    let login = ["login", "claude", "home-label"];
    assert!(setup.command().args(login).status().unwrap().success());
    assert!(accounts().ends_with("home-label  ready; number 2 in order\n"));
}

#[test]
fn accounts_added_by_login_rotate_without_a_setting_and_leave_by_logout() {
    let setup = Setup::new(json!({
        "work":{"replies":[limited()]},
        "home":{"replies":[text("FROM HOME"), text("PINNED")]}
    }));
    let psyche = |args: &[&str]| {
        let mut command = setup.command();
        let output = command
            .env("HOME", setup.path().join("user"))
            .env_remove("PSYCHE_SUBSCRIPTIONS")
            .args(args);
        output.output().unwrap()
    };
    let ask = |args: &[&str]| {
        let output = psyche(args);
        assert!(output.status.success(), "{args:?}: {output:?}");
        streams(&output).0
    };
    for name in ["work", "home"] {
        let said = ask(&["login", "claude", name]);
        assert!(
            said.contains(&format!("Remembered the account {name}.")),
            "{said}"
        );
    }
    let run = |session: &str| {
        ask(&[
            "run",
            "--model",
            "claude-opus-5-6",
            "--session",
            session,
            "Hello",
        ])
    };
    ask(&["accounts", "order", "claude", "work", "home"]);
    assert!(run("moved").contains("FROM HOME"));
    ask(&["accounts", "pin", "claude", "home"]);
    assert!(run("pinned").contains("PINNED"));
    let shown = ask(&["accounts"]);
    assert!(shown.contains("claude  work  limit reached"), "{shown}");
    assert!(
        shown.contains("claude  home  ready; active; pinned; number 2 in order\n"),
        "{shown}"
    );
    ask(&["accounts", "unpin", "claude"]);
    assert!(!ask(&["accounts"]).contains("pinned"));
    // The variable replaces the list, so changing the list would do nothing.
    let fixed = setup
        .command()
        .args(["accounts", "unpin", "claude"])
        .output()
        .unwrap();
    assert_eq!(fixed.status.code(), Some(3));

    let state = setup.path().join("home/subscriptions");
    let kept = fs::read_to_string(state.join("accounts.json")).unwrap();
    assert!(!kept.to_lowercase().contains("token") && !kept.contains("secret-marker"));
    let several = psyche(&["logout", "claude"]);
    assert_eq!(several.status.code(), Some(2));
    let why = streams(&several).1;
    assert!(why.contains("Name one of work, home"), "{why}");
    assert_eq!(
        ask(&["logout", "claude", "work"]),
        "Signed out of claude (account: work).\n"
    );
    assert!(!state.join("claude/work").exists() && state.join("claude/home").exists());
    assert_eq!(psyche(&["logout", "claude", "work"]).status.code(), Some(2));

    // The person's own client is named, never signed out with the rest.
    let own = setup.path().join("user/.claude");
    fs::create_dir_all(&own).unwrap();
    fs::write(own.join(".credentials.json"), r#"{"claudeAiOauth":{}}"#).unwrap();
    let mut command = setup.command();
    let list = json!({"claude":[
        {"account":"claude"},
        {"account":"home","config_dir":state.join("claude/home")}
    ]});
    let all = command
        .env("HOME", setup.path().join("user"))
        .env("PSYCHE_SUBSCRIPTIONS", list.to_string())
        .args(["logout", "--all"])
        .output()
        .unwrap();
    let said = streams(&all).0;
    assert!(all.status.success(), "{all:?}");
    #[cfg(target_os = "linux")]
    assert!(
        said.contains("Left claude (account: claude) alone"),
        "{said}"
    );
    assert!(
        said.contains("Signed out of claude (account: home)."),
        "{said}"
    );
    assert!(own.join(".credentials.json").exists() && !state.join("claude/home").exists());

    for help in [&["logout", "--help"][..], &["accounts", "--help"]] {
        assert!(ask(help).contains("psyche logout PROVIDER"));
    }
    for wrong in [
        &["logout"][..],
        &["logout", "claude", "-x"],
        &["accounts", "pin"],
    ] {
        assert_eq!(psyche(wrong).status.code(), Some(2), "{wrong:?}");
    }
}

#[test]
fn a_listed_chatgpt_account_is_not_ready_before_anyone_signs_in() {
    let setup = Setup::new(json!({}));
    let list = json!({"chatgpt":[{"account":"work"}]}).to_string();
    let mut command = setup.command();
    let command = command.env("PSYCHE_SUBSCRIPTIONS", list);
    let shown = streams(&command.arg("accounts").output().unwrap()).0;
    assert!(shown.ends_with("chatgpt  work  sign in again\n"), "{shown}");
}

#[test]
fn login_runs_the_official_client_for_one_listed_account() {
    let setup = Setup::new(json!({"first":{},"second":{}}));
    let login = |args: &[&str]| setup.command().arg("login").args(args).output().unwrap();
    let output = login(&["claude", "home-label"]);
    assert!(output.status.success());
    assert!(streams(&output).0.contains("Open the sign-in page"));
    let launch = setup.log("launch").pop().unwrap();
    assert_eq!(launch["account"], "second");
    assert_eq!(launch["args"], json!(["auth", "login", "--claudeai"]));
    assert_eq!(login(&["claude", "unlisted"]).status.code(), Some(2));
    assert_eq!(login(&["other"]).status.code(), Some(2));
    assert_eq!(setup.log("launch").len(), 1);
}

#[test]
fn a_missing_client_is_named_before_a_session_opens() {
    let setup = Setup::new(json!({}));
    let output = setup
        .command()
        .env("PSYCHE_CLAUDE_CLI", "/missing/claude")
        .args(["run", "--model", "claude-opus-5-6", "Hello"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(3));
    let (_, stderr) = streams(&output);
    assert!(
        stderr.contains("Install it or set PSYCHE_CLAUDE_CLI"),
        "{stderr}"
    );
    assert!(!setup.path().join("home/sessions").exists());
}
