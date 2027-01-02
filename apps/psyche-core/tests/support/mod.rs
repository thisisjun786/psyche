// SPDX-License-Identifier: AGPL-3.0-only
#[allow(dead_code)]
pub mod ahead;
#[allow(dead_code)]
pub mod stored;

use serde_json::Value;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex, Once};
use std::time::Duration;

/// Cargo builds the core binary for integration tests but omits binaries of
/// dependencies. Build its real sibling in the same target directory.
///
/// Nextest starts a process for each test, and on macOS Cargo removes and copies
/// the worker again even if nothing changed. Another test would miss it at that
/// moment, so one run builds it once.
fn worker() {
    let Ok(run) = std::env::var("NEXTEST_RUN_ID") else {
        return build();
    };
    let mut built = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(Path::new(env!("CARGO_TARGET_TMPDIR")).join("worker-of-run"))
        .unwrap();
    built.lock().unwrap();
    let mut last = String::new();
    built.read_to_string(&mut last).unwrap();
    if last != run {
        build();
        built.set_len(0).unwrap();
        built.rewind().unwrap();
        built.write_all(run.as_bytes()).unwrap();
    }
}

fn build() {
    let mut build = Command::new(env!("CARGO"));
    build.args([
        "build",
        "--locked",
        "-p",
        "psys-tools",
        "--bin",
        "psyche-worker",
    ]);
    if !cfg!(debug_assertions) {
        build.arg("--release");
    }
    assert!(build.status().unwrap().success());
}

pub fn binary() -> Command {
    static BUILD: Once = Once::new();
    BUILD.call_once(worker);
    let mut command = Command::new(env!("CARGO_BIN_EXE_psyche"));
    // Most suites follow a companion whose calls all wait for an answer.
    // tests/coding.rs covers the defaults of both.
    command
        .env_clear()
        .env("PSYCHE_POSTGRES_PROGRAMS", "")
        // Files by choice, so no conversation begins with a notice about them. A test with a
        // database empties this. tests/storage_notice.rs covers the notice.
        .env("PSYCHE_SEAT_STORAGE", "file")
        .env("PSYCHE_PRESET", "companion")
        .env("PSYCHE_APPROVALS", "every");
    command
}

pub struct Gateway {
    url: String,
    seen: Arc<Mutex<Vec<Value>>>,
}

impl Gateway {
    pub fn new(replies: Vec<String>) -> Self {
        Self::observed(replies, |_| true)
    }

    pub fn observed(
        replies: Vec<String>,
        mut respond: impl FnMut(&[u8]) -> bool + Send + 'static,
    ) -> Self {
        let mut replies = replies.into_iter();
        Self::routed(replies.len(), move |bytes| {
            respond(bytes).then(|| replies.next().unwrap())
        })
    }

    pub fn routed(
        mut remaining: usize,
        mut respond: impl FnMut(&[u8]) -> Option<String> + Send + 'static,
    ) -> Self {
        let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let url = format!("http://{}/v1", server.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let requests = seen.clone();
        std::thread::spawn(move || {
            while remaining > 0 {
                let (mut stream, _) = server.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(10)))
                    .unwrap();
                let mut input = BufReader::new(&mut stream);
                let mut length = None;
                for line in input.by_ref().lines() {
                    let line = line.unwrap();
                    if line.is_empty() {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':')
                        && k.eq_ignore_ascii_case("content-length")
                    {
                        length = Some(v.trim().parse::<usize>().unwrap());
                    }
                }
                // A connection that closes without a request, such as one meant
                // for an earlier server on this port, is no request.
                let Some(length) = length else {
                    continue;
                };
                let mut bytes = vec![0; length];
                input.read_exact(&mut bytes).unwrap();
                let request: Value = serde_json::from_slice(&bytes).unwrap();
                // A previous session's private Moirai job can race this conversation.
                if request["text"]["format"]["type"] == "json_schema"
                    || request["output_config"]["format"]["type"] == "json_schema"
                {
                    let body = r#"{"error":{"type":"invalid_request_error"}}"#;
                    let _ = write!(
                        stream,
                        "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    );
                    continue;
                }
                requests.lock().unwrap().push(request);
                let Some(reply) = respond(&bytes) else {
                    continue;
                };
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{reply}",reply.len()).unwrap();
                remaining -= 1;
            }
        });
        Self { url, seen }
    }

    pub fn base_url(&self) -> String {
        self.url.clone()
    }
    pub fn requests(&self) -> Vec<Value> {
        self.seen.lock().unwrap().clone()
    }
}

/// The number of the message in which the person said this, from the journals in a folder.
#[allow(dead_code)]
pub fn said(folder: &Path, text: &str) -> Option<u64> {
    std::fs::read_dir(folder).unwrap().find_map(|entry| {
        let path = entry.unwrap().path();
        if path.is_dir() {
            return said(&path, text);
        }
        if path.extension().is_none_or(|kind| kind != "jsonl") {
            return None;
        }
        let journal = std::fs::read_to_string(path).unwrap();
        let commits = journal
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok());
        let records = commits.flat_map(|commit| commit["lines"].as_array().cloned());
        let mut items = records
            .flatten()
            .filter_map(|line| serde_json::from_str::<Value>(line.as_str()?).ok())
            .map(|mut record| record["item"].take());
        let item = items.find(|item| {
            item["kind"] == "words" && item["data"]["text"].as_str().unwrap().contains(text)
        })?;
        item["seq"].as_u64()
    })
}

/// The request to forget what the person said, by its number in the history. The command
/// opens that conversation with `rpc`, wherever its journal is kept.
#[allow(dead_code)]
pub fn forget(mut command: Command, text: &str) -> String {
    use std::process::Stdio;
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(
        child.stdin.take().unwrap(),
        r#"{{"type":"history","id":1}}"#
    )
    .unwrap();
    let output = String::from_utf8(child.wait_with_output().unwrap().stdout).unwrap();
    let messages = output
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter_map(|event| event["messages"].as_array().cloned())
        .flatten();
    let said = messages
        .into_iter()
        .find(|said| said["role"] == "user" && said["text"].to_string().contains(text));
    let said = said.unwrap_or_else(|| panic!("no {text} in {output}"));
    format!("Forget message {}.", said["seq"])
}
