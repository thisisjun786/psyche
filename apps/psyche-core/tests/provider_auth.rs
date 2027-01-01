// SPDX-License-Identifier: AGPL-3.0-only
//! The agent's `provider_auth` tool in the installed program, with a scripted
//! official client. Only the person's answer lets it change a sign-in.
#![cfg(unix)]
#[path = "stop_work/rpc.rs"]
#[expect(dead_code)]
mod rpc;
mod support;

use psys_types::Format;
use rpc::Rpc;
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};
use support::Gateway;

fn call(args: Value) -> String {
    rpc::reply(Format::Responses, Some(("call", "provider_auth", args)))
}

fn answer() -> String {
    rpc::reply(Format::Responses, None)
}

/// One more account of Claude, signed in to a folder that Psyche made.
fn scene() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    let slot = root.path().join("home/subscriptions/claude/work");
    fs::create_dir_all(&slot).unwrap();
    fs::create_dir(root.path().join("work")).unwrap();
    let credentials = r#"{"claudeAiOauth":{"accessToken":"secret-marker"}}"#;
    fs::write(slot.join(".credentials.json"), credentials).unwrap();
    let known = json!({"claude":{"accounts":[{"account":"work","config_dir":slot}]}});
    let list = root.path().join("home/subscriptions/accounts.json");
    fs::write(list, known.to_string()).unwrap();
    let client = root.path().join("claude");
    let script = "#!/bin/sh\n[ \"$2\" = logout ] && rm \"$CLAUDE_CONFIG_DIR/.credentials.json\"\n";
    fs::write(&client, script).unwrap();
    fs::set_permissions(&client, fs::Permissions::from_mode(0o700)).unwrap();
    root
}

/// The default coding agent, whose edits ask nothing.
fn command(root: &Path, gateway: &Gateway) -> Command {
    let mut command = support::binary();
    command
        .env_remove("PSYCHE_PRESET")
        .current_dir(root.join("work"))
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", root.join("user"))
        .env("PSYCHE_HOME", root.join("home"))
        .env("PSYCHE_CLAUDE_CLI", root.join("claude"))
        .env("PSYCHE_ENGINES", "none")
        .env("PSYCHE_FORMAT", "openai-responses")
        .env("ICARUS_BASE_URL", gateway.base_url())
        .env("ICARUS_API_KEY", "fixture-only");
    command
}

#[test]
fn a_look_asks_nothing_and_a_logout_waits_for_the_person_every_time() {
    let root = scene();
    let slot = root.path().join("home/subscriptions/claude/work");
    let logout = json!({"action":"logout","provider":"claude","account":"work"});
    let gateway = Gateway::new(vec![
        call(json!({"action":"status"})),
        call(logout.clone()),
        answer(),
        call(logout),
        answer(),
    ]);
    let mut command = command(root.path(), &gateway);
    let mut rpc = Rpc::spawn(command.args(["rpc", "--session", "auth", "--model", "fixture"]));
    rpc.until("ready");
    for (id, allow) in [(1, false), (3, true)] {
        rpc.send(json!({"type":"prompt","id":id,"text":"Sign me out."}));
        let run = rpc.until("accepted")["run"].clone();
        // The look before it was not asked about.
        let question = rpc.until("permission");
        assert_eq!(question["tool"], "provider_auth");
        assert!(question.to_string().contains("logout"), "{question}");
        assert!(slot.exists());
        rpc.send(
            json!({"type":"decision","id":id + 1,"run":run,"act":question["act"],
            "revision":question["revision"],"permission":question["permission"],"allow":allow}),
        );
        rpc.until("decision");
        rpc.until("done");
        assert_eq!(slot.exists(), !allow);
    }
    rpc.finish(0);
    let requests = gateway.requests();
    assert_eq!(requests.len(), 5);
    let sent = requests.iter().map(Value::to_string).collect::<String>();
    assert!(sent.contains("claude | work | ready"));
    assert!(sent.contains("Signed out of claude (account: work)."));
    assert!(!sent.contains("secret-marker"));
}

#[test]
fn an_ordinary_session_signs_out_when_it_is_told_to() {
    let root = scene();
    let slot = root.path().join("home/subscriptions/claude/work");
    let logout = json!({"action":"logout","provider":"claude","account":"work"});
    let gateway = Gateway::new(vec![call(logout), answer()]);
    let output = command(root.path(), &gateway)
        .env_remove("PSYCHE_APPROVALS")
        .args(["run", "--model", "fixture", "Sign me out."])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(!slot.exists());
}

#[test]
fn a_command_that_allows_everything_still_changes_no_sign_in() {
    let root = scene();
    let slot = root.path().join("home/subscriptions/claude/work");
    let logout = json!({"action":"logout","provider":"claude","account":"work"});
    let gateway = Gateway::new(vec![call(logout), answer()]);
    let output = command(root.path(), &gateway)
        .args([
            "run",
            "--session",
            "auth",
            "--model",
            "fixture",
            "--allow",
            "all",
            "Go",
        ])
        .output()
        .unwrap();
    // Six reports the refused call.
    assert_eq!(output.status.code(), Some(6), "{output:?}");
    assert!(slot.join(".credentials.json").exists());
}
