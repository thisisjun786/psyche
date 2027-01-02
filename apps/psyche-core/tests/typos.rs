// SPDX-License-Identifier: AGPL-3.0-only
//! A mistyped name or a missing program is explained at once, by what to do about it.
mod support;

use serde_json::json;
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    process::Command,
};
use support::Gateway;

fn psyche(root: &std::path::Path, gateway: &Gateway) -> Command {
    let mut command = support::binary();
    command
        .env_remove("PSYCHE_SEAT_POSTGRES")
        .current_dir(root)
        .env("PSYCHE_HOME", root.join("home"))
        .env("PSYCHE_ENGINES", "none")
        .env("PSYCHE_FORMAT", "openai-responses")
        .env("PSYCHE_MODEL", "fixture")
        .env("ICARUS_BASE_URL", gateway.base_url())
        .env("ICARUS_API_KEY", "fixture-only");
    command
}

fn answer() -> String {
    let event = json!({"type":"response.completed","response":{"output":[{
        "type":"message","role":"assistant","content":[{"type":"output_text","text":"Done."}]
    }]}});
    format!("data: {event}\n\n")
}

#[test]
fn a_mistyped_grant_costs_no_answer_and_a_real_one_works_also_where_it_is_switched_off() {
    let root = tempfile::tempdir().unwrap();
    let gateway = Gateway::new(vec![answer()]);
    for allow in ["wrte", "shell,bash", "nowhere__tool"] {
        let args = ["run", "--session", "one", "--allow", allow, "Go"];
        let output = psyche(root.path(), &gateway).args(args).output().unwrap();
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(output.stdout.is_empty());
        let why = String::from_utf8(output.stderr).unwrap();
        let wrong = allow.split(',').next_back().unwrap();
        assert!(
            why.contains(&format!("unknown tool in --allow: {wrong}")),
            "{why}"
        );
        assert!(why.contains("write") && why.contains("shell"), "{why}");
    }
    assert!(gateway.requests().is_empty());
    // Not even the session was made. Memory is off here, and its tools stay real names.
    let args = ["run", "--session", "one", "--allow", "write,remember", "Go"];
    let output = psyche(root.path(), &gateway).args(args).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(gateway.requests().len(), 1);

    // A saved session checks the name too, and keeps what it had.
    let args = ["run", "--session", "one", "--allow", "wrte", "Again"];
    let output = psyche(root.path(), &gateway).args(args).output().unwrap();
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert_eq!(gateway.requests().len(), 1);

    for (name, code) in [("one", 0), ("other", 4)] {
        let args = ["cache", name];
        let output = psyche(root.path(), &gateway).args(args).output().unwrap();
        assert_eq!(output.status.code(), Some(code), "{output:?}");
        let why = String::from_utf8(output.stderr).unwrap();
        let told = why.contains("session not found: other. List the IDs with psyche sessions");
        assert_eq!(told, code == 4, "{why}");
    }
}

/// Serves the same error to every request.
fn failing(status: &'static str, code: &str) -> String {
    let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let url = format!("http://{}/v1", server.local_addr().unwrap());
    let body = json!({"error":{"code":code,"message":"private-marker"}}).to_string();
    std::thread::spawn(move || {
        for stream in server.incoming() {
            let mut reader = BufReader::new(stream.unwrap());
            let (mut length, mut line) = (0, String::new());
            while reader.read_line(&mut line).unwrap() > 2 {
                if let Some(size) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = size.trim().parse().unwrap();
                }
                line.clear();
            }
            reader.read_exact(&mut vec![0; length]).unwrap();
            let _ = write!(
                reader.get_mut(),
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
        }
    });
    url
}

#[test]
fn a_refused_key_and_a_model_that_is_not_there_are_named_as_the_cause() {
    for (status, code, told) in [
        (
            "401 Unauthorized",
            "invalid_api_key",
            "did not accept the key",
        ),
        (
            "404 Not Found",
            "model_not_found",
            "does not have this model",
        ),
        ("404 Not Found", "", "does not know this address or model"),
    ] {
        let root = tempfile::tempdir().unwrap();
        let url = failing(status, code);
        for command in ["run", "chat"] {
            let output = psyche(root.path(), &Gateway::new(vec![]))
                .env("ICARUS_BASE_URL", &url)
                .args([command, "Go"])
                .stdin(std::process::Stdio::null())
                .output()
                .unwrap();
            assert!(!output.status.success(), "{output:?}");
            let all = [output.stdout, output.stderr].concat();
            let all = String::from_utf8(all).unwrap();
            assert!(all.contains(told), "{command} {status}: {all}");
            assert!(
                !all.contains("ModelFailed") && !all.contains("private"),
                "{all}"
            );
        }
    }
}

#[test]
fn git_without_postgresql_says_how_to_add_it() {
    let root = tempfile::tempdir().unwrap();
    let gateway = Gateway::new(vec![]);
    fs::create_dir(root.path().join("empty")).unwrap();
    for setting in [None, Some("managed")] {
        let mut command = psyche(root.path(), &gateway);
        command.env("PSYCHE_POSTGRES_PROGRAMS", root.path().join("empty"));
        if let Some(setting) = setting {
            command
                .env("PSYCHE_SEAT_STORAGE", "")
                .env("PSYCHE_SEAT_POSTGRES", setting);
        }
        let output = command.args(["git", "create", "app"]).output().unwrap();
        assert_eq!(output.status.code(), Some(3), "{output:?}");
        let why = String::from_utf8(output.stderr).unwrap();
        for part in [
            "this needs PostgreSQL",
            "Install Psyche from an archive",
            "PSYCHE_POSTGRES_PROGRAMS",
            "PSYCHE_SEAT_POSTGRES",
        ] {
            assert!(why.contains(part), "{why}");
        }
        assert!(!why.contains("preparing"), "{why}");
    }
}
