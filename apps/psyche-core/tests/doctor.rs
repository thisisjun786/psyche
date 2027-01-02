// SPDX-License-Identifier: AGPL-3.0-only
//! `psyche doctor` and the models of background work and decisions. Each test
//! runs the real binary against a local server.
#[allow(dead_code)]
mod support;

use serde_json::json;
use std::{
    io::{Read, Write},
    net::TcpListener,
    sync::{Arc, Mutex},
};

const NONE: &str = "No open decisions.\n";

/// A gateway that answers everything like this, and what it was asked.
fn serve(status: &'static str, body: String) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let asked = Arc::new(Mutex::new(vec![]));
    let seen = asked.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut head = Vec::new();
            let mut byte = [0];
            while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap_or(0) == 1 {
                head.push(byte[0]);
            }
            seen.lock().unwrap().push(String::from_utf8(head).unwrap());
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    (base, asked)
}

/// An address where nothing listens any more.
fn gone() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    format!("http://{}", listener.local_addr().unwrap())
}

fn lists(models: &[&str]) -> String {
    let data: Vec<_> = models.iter().map(|id| json!({"id":id})).collect();
    json!({"object":"list","data":data}).to_string()
}

fn doctor(settings: &[(&str, &str)]) -> String {
    let root = tempfile::tempdir().unwrap();
    let output = support::binary()
        .current_dir(root.path())
        .env("HOME", root.path())
        .env("PSYCHE_HOME", root.path().join("home"))
        .envs(settings.iter().copied())
        .arg("doctor")
        .output()
        .unwrap();
    // A warning is no failure, and looking creates nothing.
    assert!(output.status.success(), "{output:?}");
    assert!(!root.path().join("home/sessions").exists());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(!text.contains("fixture-only"), "{text}");
    text
}

fn external(base: &str) -> Vec<(&'static str, &str)> {
    vec![
        ("PSYCHE_MODEL", "plum-2"),
        ("PSYCHE_FORMAT", "openai-responses"),
        ("ICARUS_BASE_URL", base),
        ("ICARUS_API_KEY", "fixture-only"),
    ]
}

#[test]
fn a_gateway_without_the_background_model_is_named_with_the_setting_that_helps() {
    let (base, asked) = serve("200 OK", lists(&["plum-2", "plum-2-small"]));
    let text = doctor(&external(&base));
    let warning = text.lines().next().unwrap();
    for part in [
        "warning: background work (",
        "extract",
        "decisions",
        "uses deepseek-flash-latest",
        "does not list it (it lists plum-2, plum-2-small)",
        "PSYCHE_BACKGROUND_MODEL",
        "PSYCHE_CALL_KINDS",
        "The model of the conversation never stands in.",
    ] {
        assert!(warning.contains(part), "{part}: {text}");
    }
    assert!(text.ends_with(NONE), "{text}");
    assert_eq!(text.lines().count(), 2, "{text}");
    // One question for the list, and none for a model.
    let asked = asked.lock().unwrap();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert!(asked[0].starts_with("GET /v1/models "), "{asked:?}");
}

#[test]
fn a_model_that_the_gateway_has_is_no_finding() {
    let (base, _) = serve("200 OK", lists(&["plum-2", "plum-2-small"]));
    let mut settings = external(&base);
    settings.push(("PSYCHE_BACKGROUND_MODEL", "plum-2-small"));
    assert_eq!(doctor(&settings), NONE);
    // Without a list, a model that somebody chose is theirs to know.
    let (base, _) = serve("404 Not Found", "{}".into());
    let mut settings = external(&base);
    let text = doctor(&settings);
    assert!(text.contains("nobody chose that model"), "{text}");
    settings.push(("PSYCHE_BACKGROUND_MODEL", "plum-2-small"));
    assert_eq!(doctor(&settings), NONE);
    // Nothing is set up at all.
    assert_eq!(doctor(&[]), NONE);
}

#[test]
fn one_kind_on_another_connection_is_looked_at_by_itself() {
    let (base, _) = serve("200 OK", lists(&["plum-2-small"]));
    let (other, _) = serve("200 OK", lists(&["pear-1"]));
    let kinds = json!({"organize":{"model":"pear-2","endpoint":
        {"url":other,"wire_format":"openai-responses","api_key_env":"PSYCHE_KEY_PEAR"}}});
    let kinds = kinds.to_string();
    let mut settings = external(&base);
    settings.push(("PSYCHE_BACKGROUND_MODEL", "plum-2-small"));
    settings.push(("PSYCHE_CALL_KINDS", &kinds));
    settings.push(("PSYCHE_KEY_PEAR", "fixture-only"));
    let text = doctor(&settings);
    assert!(
        text.starts_with("warning: background work (organize) uses pear-2, but its endpoint in PSYCHE_CALL_KINDS does not list it"),
        "{text}"
    );
    assert_eq!(text.lines().count(), 2, "{text}");
}

#[test]
fn a_gateway_that_refuses_or_does_not_answer_is_a_finding() {
    let (base, _) = serve("401 Unauthorized", "{}".into());
    let mut settings = external(&base);
    settings.push(("PSYCHE_BACKGROUND_MODEL", "plum-2-small"));
    let text = doctor(&settings);
    assert!(text.contains("refuses the key"), "{text}");
    let gone = gone();
    let mut settings = external(&gone);
    settings.push(("PSYCHE_BACKGROUND_MODEL", "plum-2-small"));
    let text = doctor(&settings);
    assert!(
        text.contains("nothing answers at the gateway at ICARUS_BASE_URL"),
        "{text}"
    );
    settings.retain(|(name, _)| *name != "ICARUS_API_KEY");
    let text = doctor(&settings);
    assert!(
        text.contains("background work cannot run: missing or invalid ICARUS_API_KEY"),
        "{text}"
    );
}

#[test]
fn decisions_with_a_server_of_their_own_are_looked_at_too() {
    let (judge, asked) = serve("405 Method Not Allowed", "{}".into());
    let judge = format!("{judge}/v1/judge");
    let settings = [
        ("PSYCHE_JUDGMENT_URL", judge.as_str()),
        ("PSYCHE_JUDGMENT_MODEL", "fig-1"),
        ("PSYCHE_JUDGMENT_API_KEY", "fixture-only"),
    ];
    assert_eq!(doctor(&settings), NONE);
    let asked = asked.lock().unwrap().join("");
    assert!(asked.starts_with("HEAD /v1/judge "), "{asked}");
    assert!(!asked.contains("fixture-only"), "{asked}");
    let gone = format!("{}/v1/judge", gone());
    let text = doctor(&[
        ("PSYCHE_JUDGMENT_URL", &gone),
        ("PSYCHE_JUDGMENT_MODEL", "fig-1"),
    ]);
    assert!(
        text.contains("decisions go to fig-1 at PSYCHE_JUDGMENT_URL, and nothing answers there"),
        "{text}"
    );
    let text = doctor(&[("PSYCHE_JUDGMENT_MODEL", "fig-1")]);
    assert!(text.contains("no conversation can start"), "{text}");
}
