// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
mod support;

use psyche_types::Format;
use serde_json::json;
use std::{process::Command, sync::mpsc, time::Duration};
use support::Gateway;

fn binary() -> Command {
    if let Some(path) = std::env::var_os("PSYCHE_TEST_INSTALLED") {
        let mut cmd = Command::new(path);
        cmd.env_clear();
        cmd
    } else {
        support::binary()
    }
}

fn reply(format: Format, text: &str) -> String {
    let events = match format {
        Format::Messages => vec![
            json!({"type":"message_start","message":{}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":text}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"}}),
            json!({"type":"message_stop"}),
        ],
        Format::Responses => vec![json!({"type":"response.completed","response":{"output":[
            {"type":"message","role":"assistant","content":[{"type":"output_text","text":text}]}
        ]}})],
    };
    events.iter().map(|e| format!("data: {e}\n\n")).collect()
}

fn reopen(format: Format, defaults: bool, kill: bool) {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let (sent, bodies) = mpsc::channel();
    let (release, killed) = mpsc::channel();
    let mut hold = kill;
    let gateway = Gateway::observed(
        vec![reply(format, "FIRST"), reply(format, "SECOND")],
        move |bytes| {
            sent.send(bytes.to_vec()).unwrap();
            if std::mem::take(&mut hold) {
                killed.recv_timeout(Duration::from_secs(15)).unwrap();
                return false;
            }
            true
        },
    );
    let command = |prompt: &str| {
        let mut cmd = binary();
        cmd.current_dir(&work)
            .env("PSYCHE_HOME", root.path())
            .env("ICARUS_BASE_URL", gateway.base_url())
            .env("ICARUS_API_KEY", "local")
            .env("PSYCHE_FORMAT", format.name())
            .args(["run", "--model", "fixture", "--session", "same"]);
        if !defaults {
            cmd.args(["--engines", "none"]);
        }
        cmd.arg(prompt);
        cmd
    };
    let send = |prompt, answer| {
        let output = command(prompt).output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(String::from_utf8(output.stdout).unwrap().trim(), answer);
    };
    let receive = || bodies.recv_timeout(Duration::from_secs(15)).unwrap();
    if kill {
        let mut child = command("initial-marker").spawn().unwrap();
        let interrupted = receive();
        child.kill().unwrap();
        assert!(!child.wait().unwrap().success());
        release.send(()).unwrap();
        send("next-marker", "SECOND");
        assert_eq!(receive(), interrupted);
    } else {
        send("initial-marker", "FIRST");
        receive();
        send("next-marker", "SECOND");
    }
    let body = String::from_utf8(receive()).unwrap();
    for text in ["initial-marker", "FIRST", "next-marker"] {
        assert_eq!(body.matches(text).count(), 1, "{body}");
    }
    assert_eq!(gateway.requests().len(), if kill { 3 } else { 2 });
}

macro_rules! cases {
    ($format:ident, $defaults:literal, $finished:ident, $killed:ident) => {
        #[test]
        fn $finished() {
            reopen(Format::$format, $defaults, false);
        }
        #[test]
        fn $killed() {
            reopen(Format::$format, $defaults, true);
        }
    };
}

cases!(Messages, false, messages_none, messages_none_killed);
cases!(Messages, true, messages_default, messages_default_killed);
cases!(Responses, false, responses_none, responses_none_killed);
cases!(Responses, true, responses_default, responses_default_killed);

#[test]
fn repeated_pieria_additions_resume_but_changed_additions_are_refused() {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let gateway = Gateway::new(vec![
        reply(Format::Responses, "FIRST"),
        reply(Format::Responses, "SECOND"),
    ]);
    let run = |addition: &str| {
        binary()
            .current_dir(&work)
            .env("PSYCHE_HOME", root.path())
            .env("ICARUS_BASE_URL", gateway.base_url())
            .env("ICARUS_API_KEY", "local")
            .env("PSYCHE_FORMAT", Format::Responses.name())
            .args(["run", "--model", "fixture", "--session", "same"])
            .args(["--append-instructions", addition, "Hello"])
            .output()
            .unwrap()
    };
    assert!(run("Be brief.").status.success());
    let changed = run("Be brief");
    assert_eq!(changed.status.code(), Some(4));
    assert!(String::from_utf8_lossy(&changed.stderr).contains("instructions"));
    assert_eq!(gateway.requests().len(), 1);
    assert!(run("Be brief.").status.success());
    assert_eq!(gateway.requests().len(), 2);
}
