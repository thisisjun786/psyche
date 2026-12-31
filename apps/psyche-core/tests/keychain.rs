// SPDX-License-Identifier: AGPL-3.0-only
//! Provider keys in the system keychain, from `psyche key` to the provider.
//! macOS uses the real login keychain. Elsewhere a script stands in for
//! `secret-tool`, so no test needs a D-Bus session.
#[allow(dead_code)]
mod support;

use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::Path,
    process::{Command, Output, Stdio},
    sync::mpsc,
};

const KEY: &str = r#"test-only"key\0123456789"#;

struct Fixture {
    root: tempfile::TempDir,
    account: String,
}

/// Removes the entry even when an assertion fails.
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.psyche(&["key", "delete", &self.account]).output();
    }
}

impl Fixture {
    fn new(label: &str) -> Self {
        let root = tempfile::tempdir().unwrap();
        for folder in ["work", "store"] {
            fs::create_dir(root.path().join(folder)).unwrap();
        }
        let account = format!("psyche-test-{label}-{}", std::process::id());
        Self { root, account }
    }

    fn psyche(&self, args: &[&str]) -> Command {
        let tools = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../crates/model/tests/fixtures/secret-tool"
        );
        let mut command = support::binary();
        command
            .current_dir(self.root.path().join("work"))
            .env("PSYCHE_HOME", self.root.path().join("home"))
            .env("PATH", format!("{tools}:/usr/bin:/bin"))
            .env("FAKE_SECRET_STORE", self.root.path().join("store"))
            .stdin(Stdio::null())
            .args(args);
        // The login keychain is found through the home folder.
        #[cfg(target_os = "macos")]
        command.env("HOME", std::env::var_os("HOME").unwrap());
        command
    }

    fn key(&self, action: &str, input: &str) -> Output {
        let mut child = self
            .psyche(&["key", action, &self.account])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // Only `set` reads its input.
        let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
        let output = child.wait_with_output().unwrap();
        assert!(!shown(&output).contains(KEY));
        output
    }

    fn riya(&self, base: &str, args: &[&str]) -> Command {
        let mut command = self.psyche(args);
        command
            .env("PSYCHE_ENGINES", "none")
            .env("PSYCHE_GATEWAY", "RIYA")
            .env("PSYCHE_FORMAT", "openai-responses")
            .env("RIYA_ACCOUNT", &self.account)
            .env("ICARUS_BASE_URL", base);
        command
    }
}

fn shown(output: &Output) -> String {
    let text = |bytes| String::from_utf8_lossy(bytes).into_owned();
    text(&output.stdout) + &text(&output.stderr)
}

fn reply(delta: Value, reason: &str) -> String {
    let event =
        json!({"model":"fixture","choices":[{"index":0,"delta":delta,"finish_reason":reason}]});
    format!("data: {event}\n\ndata: [DONE]\n\n")
}

/// Answers each request in turn and returns what it was sent.
fn provider(replies: Vec<String>) -> (String, mpsc::Receiver<(String, String)>) {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}/v1", server.local_addr().unwrap());
    let (send, received) = mpsc::channel();
    std::thread::spawn(move || {
        for reply in replies {
            let (mut stream, _) = server.accept().unwrap();
            let mut input = BufReader::new(stream.try_clone().unwrap());
            let (mut headers, mut length) = (String::new(), 0);
            loop {
                let mut line = String::new();
                input.read_line(&mut line).unwrap();
                if line.trim().is_empty() {
                    break;
                }
                if let Some(size) = line.to_lowercase().strip_prefix("content-length:") {
                    length = size.trim().parse().unwrap();
                }
                headers.push_str(&line);
            }
            let mut body = vec![0; length];
            input.read_exact(&mut body).unwrap();
            send.send((headers, String::from_utf8(body).unwrap()))
                .unwrap();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{reply}"
            )
            .unwrap();
        }
    });
    (base, received)
}

/// Every file and file name below a folder, as one text.
fn everything(folder: &Path) -> String {
    let mut text = String::new();
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        text += &path.to_string_lossy();
        if path.is_dir() {
            text += &everything(&path);
        } else {
            text += &String::from_utf8_lossy(&fs::read(&path).unwrap());
        }
    }
    text
}

fn assert_absent(text: &str, place: &str) {
    let escaped = serde_json::to_string(KEY).unwrap();
    let twice = serde_json::to_string(&escaped).unwrap();
    for form in [KEY, escaped.trim_matches('"'), twice.trim_matches('"')] {
        assert!(!text.contains(form), "the key reached {place}");
    }
}

#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "writes and removes one entry in the unlocked login keychain"
)]
fn a_keychain_key_reaches_the_provider_and_nothing_else() {
    let fixture = Fixture::new("leak");
    let work = fixture.root.path().join("work");
    let missing = fixture.key("check", "");
    assert_eq!(missing.status.code(), Some(1), "{}", shown(&missing));
    let stored = fixture.key("set", &format!("{KEY}\n"));
    assert!(stored.status.success(), "{}", shown(&stored));
    let reference = format!("RIYA_KEYCHAIN:psyche/{}", fixture.account);
    assert!(shown(&stored).contains(&reference));
    assert_eq!(fixture.key("check", "").stdout, b"ready\n");

    let shell = json!({"command":"env > seen.txt; env"}).to_string();
    for (session, chosen) in [("unset", None), ("named", Some(&reference))] {
        let (base, received) = provider(vec![
            reply(
                json!({"tool_calls":[{"index":0,"id":"c1","type":"function",
                    "function":{"name":"shell","arguments":shell}}]}),
                "tool_calls",
            ),
            reply(json!({"content":"ALL DONE"}), "stop"),
        ]);
        let mut command = fixture.riya(
            &base,
            &[
                "run",
                "--session",
                session,
                "--model",
                "fixture",
                "--allow",
                "all",
                "--jsonl",
                "Go",
            ],
        );
        if let Some(reference) = chosen {
            command.env("ICARUS_API_KEY", reference);
        }
        let output = command.output().unwrap();
        let requests: Vec<_> = received.try_iter().collect();
        assert!(!requests.is_empty(), "{}", shown(&output));
        for (headers, body) in &requests {
            assert!(headers.contains(&format!("Bearer {KEY}")));
            assert_absent(body, "a request body");
        }
        assert_eq!(requests.len(), 2, "{}", shown(&output));
        assert_absent(&shown(&output), "the output");
        let seen = fs::read_to_string(work.join("seen.txt")).unwrap();
        assert!(seen.contains("PATH="));
        assert_absent(&seen, "the shell environment");
        for name in ["ICARUS_", "RIYA_", "PSYCHE_GATEWAY"] {
            assert!(!seen.contains(name), "{name} reached the shell");
        }
    }
    let home = everything(&fixture.root.path().join("home"));
    assert_absent(&home, "the Psyche home");

    // The list names the entry that the settings use, never the key.
    let list = fixture.riya("http://127.0.0.1:9", &["accounts"]).output();
    let list = shown(&list.unwrap());
    let row = format!("key  {}  ready, in the system keychain", fixture.account);
    assert!(list.contains(&row), "{list}");
    assert_absent(&list, "the list of accounts");
    let logout = format!("key:{}", fixture.account);
    let deleted = fixture.psyche(&["logout", &logout]).output().unwrap();
    assert!(
        shown(&deleted).starts_with("Deleted the stored key"),
        "{}",
        shown(&deleted)
    );
    assert_eq!(fixture.key("delete", "").status.code(), Some(1));
    let refused = fixture
        .riya(
            "http://127.0.0.1:9",
            &["run", "--session", "late", "--model", "fixture", "Go"],
        )
        .output()
        .unwrap();
    assert_eq!(refused.status.code(), Some(3));
    assert!(shown(&refused).contains("psyche key set"));
}

#[test]
fn key_commands_refuse_bad_names_and_keys_without_repeating_them() {
    let fixture = Fixture::new("usage");
    for args in [
        &["key"][..],
        &["key", "get", "research"],
        &["key", "set", "research", "private-marker"],
        &["key", "check", "-private-marker"],
    ] {
        let output = fixture.psyche(args).output().unwrap();
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(!shown(&output).contains("private-marker"));
    }
    for key in [
        "",
        "short",
        "private marker",
        "private-marker\nsecond-line\n",
    ] {
        let output = fixture.key("set", key);
        assert_eq!(output.status.code(), Some(2), "{key:?}");
        assert!(!shown(&output).contains("private"));
    }
}

#[test]
#[cfg(not(target_os = "macos"))]
fn without_a_secret_service_psyche_stops_before_opening_a_session() {
    let fixture = Fixture::new("headless");
    fs::write(fixture.root.path().join("store/mode"), "headless\n").unwrap();
    let start = std::time::Instant::now();
    for path in [None, Some("/nonexistent")] {
        let mut command = fixture.riya(
            "http://127.0.0.1:9",
            &["run", "--session", "one", "--model", "fixture", "Go"],
        );
        if let Some(path) = path {
            command.env("PATH", path);
        }
        let output = command.output().unwrap();
        assert_eq!(output.status.code(), Some(3), "{}", shown(&output));
        assert!(shown(&output).contains("no system keychain answered"));
    }
    assert!(start.elapsed().as_secs() < 30);
    assert!(!fixture.root.path().join("home/sessions").exists());
}
