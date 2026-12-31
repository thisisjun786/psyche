// SPDX-License-Identifier: AGPL-3.0-only
//! One session across every provider this computer is signed in to: what a
//! plain start finds, and how a conversation moves between them. The official
//! clients are scripted, so no account, credential or provider is involved.
#![cfg(unix)]
#[allow(dead_code)]
mod support;

#[path = "stop_work/rpc.rs"]
#[expect(dead_code)]
mod rpc;

use rpc::Rpc;
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::Command,
    sync::atomic::{AtomicU64, Ordering},
};
use support::Gateway;

const OPAQUE: &str = "bound-to-the-first-provider";

fn said(text: &str) -> Value {
    json!({"content":[{"type":"text","text":text}],"stop":"end_turn"})
}

/// An answer of the first provider, with reasoning only that provider can read.
fn response(text: &str) -> String {
    let event = json!({"type":"response.completed","response":{"output":[
        {"type":"reasoning","id":"rs_1","summary":[],"encrypted_content":OPAQUE},
        {"type":"message","role":"assistant","content":[{"type":"output_text","text":text}]}
    ]}});
    format!("data: {event}\n\n")
}

/// A home that is signed in to Claude, ChatGPT and Antigravity.
struct Home {
    root: tempfile::TempDir,
}

impl Home {
    fn new(claude: Value, antigravity: Value) -> Self {
        let root = tempfile::tempdir().unwrap();
        let home = Self { root };
        for folder in ["work", "claude", "agy", ".codex", ".gemini/antigravity-cli"] {
            fs::create_dir_all(home.path(folder)).unwrap();
        }
        let write = |name: &str, value: Value| {
            fs::write(home.path(name), value.to_string()).unwrap();
        };
        write(".claude.json", json!({"oauthAccount":{}}));
        write(
            ".codex/auth.json",
            json!({"auth_mode":"chatgpt","tokens":{"access_token":"fixture","account_id":"b"}}),
        );
        write(".gemini/antigravity-cli/antigravity-oauth-token", json!({}));
        let default = |replies| json!({"default":{"replies":replies}});
        write("claude/script.json", json!({"accounts":default(claude)}));
        write("agy/script.json", default(antigravity));
        for name in ["claude", "agy"] {
            let fixture = format!(
                "{}/../../crates/model/tests/fixtures/{name}_cli.py",
                env!("CARGO_MANIFEST_DIR")
            );
            let folder = home.path(name);
            let program = folder.join("client");
            let text = format!(
                "#!/bin/sh\nexec python3 -I '{fixture}' '{}' \"$@\"\n",
                folder.display()
            );
            fs::write(&program, text).unwrap();
            fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
        }
        home
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    fn command(&self) -> Command {
        let mut command = support::binary();
        command
            .current_dir(self.path("work"))
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("TZ", "UTC0")
            .env("HOME", self.root.path())
            .env("PSYCHE_HOME", self.path("psyche"))
            .env("PSYCHE_ENGINES", "none")
            .env("PSYCHE_CLAUDE_CLI", self.path("claude/client"))
            .env("PSYCHE_ANTIGRAVITY_BIN", self.path("agy/client"));
        command
    }

    fn open(&self, model: &str, gateway: Option<&Gateway>) -> (Rpc, Value) {
        self.open_with(model, gateway, &[])
    }

    fn open_with(
        &self,
        model: &str,
        gateway: Option<&Gateway>,
        settings: &[(&str, &str)],
    ) -> (Rpc, Value) {
        let mut command = self.command();
        if let Some(gateway) = gateway {
            command
                .env("PSYCHE_FORMAT", "openai-responses")
                .env("ICARUS_BASE_URL", gateway.base_url())
                .env("ICARUS_API_KEY", "fixture-only");
        }
        command
            .envs(settings.iter().copied())
            .args(["rpc", "--session", "talk", "--model", model]);
        let rpc = Rpc::spawn(&mut command);
        let ready = rpc.until("ready");
        (rpc, ready)
    }

    /// What the client of this provider would have sent.
    fn requests(&self, name: &str) -> Vec<Value> {
        let log = fs::read_to_string(self.path(name).join("log.jsonl"));
        log.unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|entry| entry["kind"] == "request")
            .collect()
    }
}

/// Core refuses an ID it has seen.
fn fresh() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

fn change(rpc: &mut Rpc, model: &str, provider: Option<&str>) -> Value {
    let mut request = json!({"type":"change_model","id":fresh(),"model":model});
    if let Some(provider) = provider {
        request["provider"] = provider.into();
    }
    rpc.send(request);
    rpc.until("model_changed")
}

fn turn(rpc: &mut Rpc, text: &str) -> Value {
    rpc.send(json!({"type":"prompt","id":fresh(),"text":text}));
    rpc.until("accepted");
    rpc.until("done")
}

fn models(rpc: &mut Rpc) -> Vec<Value> {
    rpc.send(json!({"type":"models","id":fresh()}));
    rpc.until("models")["routes"].as_array().unwrap().clone()
}

#[test]
fn every_signed_in_provider_is_found_without_a_gateway_setting() {
    let home = Home::new(json!([]), json!([]));
    let output = home.command().arg("accounts").output().unwrap();
    let shown = String::from_utf8(output.stdout).unwrap();
    for provider in ["claude", "chatgpt", "antigravity"] {
        let row = shown.lines().find(|line| line.starts_with(provider));
        let row = row.unwrap_or_else(|| panic!("no {provider} in {shown}"));
        assert!(row.contains("ready"), "{row}");
        // A new conversation starts on ChatGPT, which needs no other program.
        assert_eq!(row.contains("; active"), provider == "chatgpt", "{row}");
    }

    let (mut rpc, _) = home.open("claude-opus-5-6", None);
    let routes = models(&mut rpc);
    let found: Vec<_> = routes
        .iter()
        .map(|r| r["provider"].as_str().unwrap())
        .collect();
    // The name of the model chose Claude, so that leads.
    assert_eq!(found, ["claude", "chatgpt", "antigravity"]);
    for (at, route) in routes.iter().enumerate() {
        assert_eq!(route["active"], at == 0, "{route}");
        // `ready` goes without saying.
        assert!(route["state"].is_null(), "{route}");
        assert!(!route["models"].as_array().unwrap().is_empty(), "{route}");
        assert!(route["setting"].is_null(), "{route}");
    }
    // Looking asked no provider anything.
    assert!(home.requests("claude").is_empty() && home.requests("agy").is_empty());
    rpc.finish(0);
}

#[test]
fn a_conversation_moves_to_another_provider_and_back_without_opaque_reasoning() {
    let home = Home::new(json!([said("Claude heard you.")]), json!([]));
    let gateway = Gateway::new(vec![response("The word is plum."), response("Back again.")]);
    let (mut rpc, _) = home.open("fixture", Some(&gateway));
    turn(&mut rpc, "Remember the word plum.");

    let moved = change(&mut rpc, "claude-opus-5-6", Some("claude"));
    assert_eq!(
        (&moved["model"], &moved["provider"]),
        (&json!("claude-opus-5-6"), &json!("claude"))
    );
    rpc.send(json!({"type":"status","id":fresh()}));
    let status = rpc.until("status");
    assert_eq!(
        (&status["model"], &status["provider"]),
        (&moved["model"], &moved["provider"])
    );
    turn(&mut rpc, "What was the word?");
    let asked = home.requests("claude");
    assert_eq!(asked.len(), 1);
    let sent = asked[0]["messages"].to_string();
    for part in [
        "Remember the word plum.",
        "The word is plum.",
        "What was the word?",
    ] {
        assert!(sent.contains(part), "{part} is missing in {sent}");
    }
    assert!(!asked[0].to_string().contains(OPAQUE));

    change(&mut rpc, "gateway:fixture", None);
    turn(&mut rpc, "And now?");
    let requests = gateway.requests();
    assert_eq!(requests.len(), 2);
    assert!(requests[1].to_string().contains("Claude heard you."));
    rpc.finish(0);
}

#[test]
fn a_model_name_alone_moves_an_empty_conversation_and_a_reopened_one_stays() {
    let home = Home::new(
        json!([said("Claude again.")]),
        json!([{"text":["Antigravity here."]}]),
    );
    let (mut rpc, _) = home.open("claude-opus-5-6", None);
    let moved = change(&mut rpc, "gemini-4-neon", None);
    assert_eq!(moved["provider"], "antigravity");
    turn(&mut rpc, "Who answers?");
    assert_eq!(home.requests("agy").len(), 1);
    assert!(home.requests("claude").is_empty());
    rpc.finish(0);

    let mut command = home.command();
    command.args(["rpc", "--session", "talk"]);
    let mut rpc = Rpc::spawn(&mut command);
    rpc.until("ready");
    rpc.send(json!({"type":"status","id":fresh()}));
    let status = rpc.until("status");
    assert_eq!(status["model"], "gemini-4-neon");
    assert_eq!(status["provider"], "antigravity");
    assert_eq!(change(&mut rpc, "opus", None)["provider"], "claude");
    turn(&mut rpc, "And you?");
    let asked = home.requests("claude");
    assert!(
        asked[0]["messages"]
            .to_string()
            .contains("Antigravity here.")
    );
    rpc.finish(0);
}

#[test]
fn a_chosen_gateway_keeps_the_session_and_only_names_the_others() {
    let home = Home::new(json!([said("Still Claude.")]), json!([]));
    let pin = [("PSYCHE_GATEWAY", "claude-subscription")];
    let (mut rpc, _) = home.open_with("claude-opus-5-6", None, &pin);
    let routes = models(&mut rpc);
    assert_eq!(routes[0]["provider"], "claude");
    assert!(routes.len() > 1);
    for other in &routes[1..] {
        assert!(
            other["models"].as_array().is_none_or(Vec::is_empty),
            "{other}"
        );
        assert!(
            other["setting"]
                .as_str()
                .unwrap()
                .starts_with("PSYCHE_GATEWAY=")
        );
    }
    rpc.send(json!({"type":"change_model","id":fresh(),"model":"gemini-4-neon","provider":"antigravity"}));
    let refused = rpc.until("error");
    assert!(refused.to_string().contains("PSYCHE_GATEWAY"), "{refused}");
    turn(&mut rpc, "Are you there?");
    assert_eq!(home.requests("claude").len(), 1);
    rpc.finish(0);
}

#[test]
fn a_provider_nobody_signed_in_to_is_refused_and_changes_nothing() {
    let home = Home::new(json!([said("Still here.")]), json!([]));
    let (mut rpc, _) = home.open("claude-opus-5-6", None);
    rpc.send(json!({"type":"change_model","id":fresh(),"model":"grok-5"}));
    let refused = rpc.until("error");
    assert!(refused.to_string().contains("not signed in"), "{refused}");
    turn(&mut rpc, "Are you there?");
    assert_eq!(home.requests("claude").len(), 1);
    rpc.finish(0);
}

#[test]
fn an_antigravity_account_that_a_setting_names_is_found_without_its_token_file() {
    let home = Home::new(json!([]), json!([]));
    fs::remove_file(home.path(".gemini/antigravity-cli/antigravity-oauth-token")).unwrap();
    let found = |settings: &[(&str, &str)]| {
        let (mut rpc, _) = home.open_with("claude-opus-5-6", None, settings);
        let routes = models(&mut rpc);
        rpc.finish(0);
        routes.iter().any(|r| r["provider"] == "antigravity")
    };
    assert!(!found(&[]));
    let named = r#"{"antigravity":[{"account":"work"}]}"#;
    assert!(found(&[("PSYCHE_SUBSCRIPTIONS", named)]));
}
