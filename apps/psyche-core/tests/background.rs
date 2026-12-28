// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
mod support;

use psyche_cognition::mind::{engine::kind, recall::MemoryView};
use psyche_cognition::moirai::Moirai;
use psyche_outlets::{commit::Commit, past::Past, run::Worker};
use psyche_record::Sessions;
use psyche_runtime::drive::seat::FileSeat;
use psyche_types::{At, Owner};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, ErrorKind, Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

const LIMIT: Duration = Duration::from_secs(10);

/// The worker behind Moirai. Core runs `Mind` unless `PSYCHE_MIND` is off.
#[derive(Clone, Copy, PartialEq)]
enum Memory {
    Mind,
    Legacy,
}

impl Memory {
    fn select(self, command: &mut Command) {
        match self {
            Self::Mind => command.env_remove("PSYCHE_MIND"),
            Self::Legacy => command.env("PSYCHE_MIND", "off"),
        };
    }

    fn draw(self) -> &'static str {
        match self {
            Self::Mind => "form_draw",
            Self::Legacy => "moirai_draw",
        }
    }

    fn nothing(self) -> &'static str {
        match self {
            Self::Mind => r#"{"claims":[]}"#,
            Self::Legacy => r#"{"facts":[]}"#,
        }
    }
}
const SEED: &str = "My orchard is in Bristol.";

fn completed(text: &str) -> String {
    let message = json!({"type":"message","role":"assistant",
        "content":[{"type":"output_text","text":text}]});
    let done = json!({"type":"response.completed","response":{"output":[message]}});
    format!("data: {done}\n\n")
}

fn event(text: &str) -> String {
    let delta = json!({"type":"response.output_text.delta","delta":text});
    format!("data: {delta}\n\n{}", completed(text))
}

struct Run {
    child: Child,
    root: PathBuf,
}

impl Drop for Run {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Run {
    fn start(
        root: &Path,
        url: &str,
        session: &str,
        engines: &str,
        (memory, wait): (Memory, bool),
        text: &str,
    ) -> Self {
        let mut cmd = support::binary();
        memory.select(&mut cmd);
        cmd.current_dir(root.join("work"))
            .env("PSYCHE_HOME", root)
            .env("PSYCHE_FORMAT", "openai-responses")
            .env("ICARUS_BASE_URL", url)
            .env("ICARUS_API_KEY", "local")
            .args(["run", "--model", "fixture", "--session", session])
            .args(["--engines", engines])
            .stdin(Stdio::null())
            .stdout(std::fs::File::create(root.join("stdout")).unwrap())
            .stderr(std::fs::File::create(root.join("stderr")).unwrap());
        if wait {
            cmd.arg("--wait-engines");
        }
        Self {
            child: cmd.arg(text).spawn().unwrap(),
            root: root.into(),
        }
    }

    fn success(mut self, limit: Duration) -> String {
        let deadline = Instant::now() + limit;
        let status = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < deadline, "exit timeout: {limit:?}");
            thread::sleep(Duration::from_millis(5));
        };
        let stderr = std::fs::read_to_string(self.root.join("stderr")).unwrap();
        let stdout = std::fs::read_to_string(self.root.join("stdout")).unwrap();
        assert!(status.success(), "{status}: {stderr}");
        assert!(stdout.contains("DONE"), "{stdout:?} {stderr}");
        stderr
    }
}

fn seed() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("work")).unwrap();
    let gateway = support::Gateway::new(vec![event("DONE")]);
    let url = gateway.base_url();
    Run::start(
        root.path(),
        &url,
        "seed",
        "none",
        (Memory::Mind, false),
        SEED,
    )
    .success(LIMIT);
    assert_eq!(gateway.requests().len(), 1);
    root
}

struct Request {
    stream: TcpStream,
    body: Value,
}

impl Request {
    fn accept(server: &TcpListener) -> Self {
        let deadline = Instant::now() + LIMIT;
        let mut stream = loop {
            match server.accept() {
                Ok((stream, _)) => break stream,
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline, "missing gateway request");
                    thread::sleep(Duration::from_millis(5));
                }
                Err(e) => panic!("{e}"),
            }
        };
        stream.set_nonblocking(false).unwrap();
        stream.set_read_timeout(Some(LIMIT)).unwrap();
        stream.set_write_timeout(Some(LIMIT)).unwrap();
        let mut input = BufReader::new(&mut stream);
        let mut length = None;
        for line in input.by_ref().lines() {
            let line = line.unwrap();
            if line.is_empty() {
                break;
            }
            if let Some((key, value)) = line.split_once(':')
                && key.eq_ignore_ascii_case("content-length")
            {
                length = Some(value.trim().parse::<usize>().unwrap());
            }
        }
        let mut bytes = vec![0; length.unwrap()];
        input.read_exact(&mut bytes).unwrap();
        let body = serde_json::from_slice(&bytes).unwrap();
        Self { stream, body }
    }

    fn input(&self, stage: &str) -> Value {
        let format = &self.body["text"]["format"];
        assert_eq!(format["type"], "json_schema");
        assert_eq!(format["name"], stage);
        let text = &self.body["input"][0]["content"][0]["text"];
        serde_json::from_str(text.as_str().unwrap()).unwrap()
    }

    fn reply(mut self, status: &str, mime: &str, body: &str) {
        write!(
            self.stream,
            "HTTP/1.1 {status}\r\nContent-Type: {mime}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    }

    fn answer(self, text: &str) {
        self.reply("200 OK", "text/event-stream", &event(text));
    }
}

// Wait for both calls before answering either, regardless of scheduling order.
fn concurrent(
    root: &Path,
    session: &str,
    (memory, wait): (Memory, bool),
) -> (Run, TcpListener, Request) {
    let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    server.set_nonblocking(true).unwrap();
    let url = format!("http://{}/v1", server.local_addr().unwrap());
    let run = Run::start(root, &url, session, "moirai", (memory, wait), "Hello");
    let mut chat = Request::accept(&server);
    let mut private = Request::accept(&server);
    if chat.body["text"]["format"]["type"] == "json_schema" {
        std::mem::swap(&mut chat, &mut private);
    }
    assert!(chat.body["text"]["format"].is_null());
    let input = private.input(memory.draw());
    match memory {
        Memory::Mind => assert_eq!(input["new"][0]["text"], SEED),
        Memory::Legacy => assert_eq!(input["session"], "seed"),
    }
    chat.answer("DONE");
    (run, server, private)
}

#[tokio::test]
async fn default_exits_with_draw_in_flight_and_wait_resumes_it() {
    resume_mind(event).await;
}

#[tokio::test]
async fn completed_message_without_deltas_reaches_verification_and_commit() {
    resume_mind(completed).await;
}

#[tokio::test]
async fn legacy_worker_exits_with_draw_in_flight_and_wait_resumes_it() {
    resume_draw(event).await;
}

#[tokio::test]
async fn legacy_completed_message_without_deltas_reaches_verification_and_commit() {
    resume_draw(completed).await;
}

async fn resume_mind(private_response: fn(&str) -> String) {
    let dir = seed();
    let root = dir.path();
    let sessions = root.join("sessions");
    let owner = Owner::new("psyche", "local", "core").unwrap();
    let open = || Arc::new(FileSeat::open(sessions.join("engines.json")).unwrap());
    let (run, server, held) = concurrent(root, "second", (Memory::Mind, false));
    run.success(Duration::from_secs(3));
    let pending = held.input("form_draw");
    drop((held, server));
    let rows = open().read("moirai", &owner, 0, 10).await.unwrap();
    assert!(rows.iter().all(|r| r.proposal.kind != kind::CLAIM));

    let (mut run, server, draw) = concurrent(root, "third", (Memory::Mind, true));
    assert_eq!(draw.input("form_draw"), pending);
    let past = Arc::new(Sessions::at(&sessions));
    let deadline = Instant::now() + LIMIT;
    while past.ended(&owner).await.unwrap().len() != 3 {
        assert!(Instant::now() < deadline, "foreground run never ended");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(run.child.try_wait().unwrap().is_none());

    // Not the words as spoken, so the claim needs a second look.
    let kept = "The orchard is in Bristol, 1 city.";
    let line = &pending["new"][0];
    assert_eq!(line["role"], "person");
    let claim = json!({"line":line["line"],"quote":SEED,"text":kept,"holder":line["speaker"],
        "kind":"fact","origin":null,"about":[],"relation":null,"from":null,"through":null,
        "always":false});
    let answer = |request: Request, text: &str| {
        request.reply("200 OK", "text/event-stream", &private_response(text));
    };
    answer(draw, &json!({"claims":[claim]}).to_string());
    let check = Request::accept(&server);
    assert_eq!(check.input("form_check")["claims"][0]["text"], kept);
    answer(
        check,
        r#"{"verdicts":[{"number":1,"verdict":"supported"}]}"#,
    );
    // Both later sessions are read as well, and hold nothing to keep.
    let mut later = Vec::new();
    while later.len() < 4 {
        let draw = Request::accept(&server);
        let input = draw.input("form_draw");
        later.extend(
            input["new"]
                .as_array()
                .unwrap()
                .iter()
                .map(|l| l["text"].as_str().unwrap().to_owned()),
        );
        answer(draw, Memory::Mind.nothing());
    }
    assert_eq!(later, ["Hello", "DONE", "Hello", "DONE"]);
    run.success(LIMIT);

    let seat = open();
    let rows = seat.read("moirai", &owner, 0, usize::MAX).await.unwrap();
    let claims: Vec<Value> = rows
        .iter()
        .filter(|r| r.proposal.kind == kind::CLAIM)
        .map(|r| serde_json::from_str(&r.proposal.body.0).unwrap())
        .collect();
    assert_eq!(claims.len(), 1);
    assert_eq!(claims[0]["text"], kept);
    let worker = psyche_core::live::memory_engine(
        seat,
        past,
        Arc::new(MemoryView::default()),
        "fixture".into(),
    );
    assert!(worker.next(&owner, At(0)).await.unwrap().is_none());
}

async fn resume_draw(private_response: fn(&str) -> String) {
    let dir = seed();
    let root = dir.path();
    let sessions = root.join("sessions");
    let owner = Owner::new("psyche", "local", "core").unwrap();
    let open = || Arc::new(FileSeat::open(sessions.join("engines.json")).unwrap());
    let (run, server, held) = concurrent(root, "second", (Memory::Legacy, false));
    run.success(Duration::from_secs(3));
    let pending = held.input("moirai_draw");
    drop((held, server));
    let rows = open().read("moirai", &owner, 0, 10).await.unwrap();
    assert!(rows.is_empty());

    let (mut run, server, draw) = concurrent(root, "third", (Memory::Legacy, true));
    assert_eq!(draw.input("moirai_draw"), pending);
    let past = Arc::new(Sessions::at(&sessions));
    let deadline = Instant::now() + LIMIT;
    while past.ended(&owner).await.unwrap().len() != 3 {
        assert!(Instant::now() < deadline, "foreground run never ended");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(run.child.try_wait().unwrap().is_none());

    let line = pending["lines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|line| line["by"] == "person")
        .unwrap();
    assert_eq!(line["text"], SEED);
    let fact = json!({"message":line["id"],"date":line["date"],"quote":SEED,
        "text":SEED,"standing":false,"how":null,"replaces":null});
    let answer = |request: Request, text: &str| {
        request.reply("200 OK", "text/event-stream", &private_response(text));
    };
    answer(draw, &json!({"facts":[fact]}).to_string());
    let verify = Request::accept(&server);
    let input = verify.input("moirai_verify");
    assert_eq!(input["draft"]["facts"][0]["quote"], SEED);
    answer(verify, r#"{"keep":[0]}"#);
    for session in ["second", "third"] {
        let draw = Request::accept(&server);
        assert_eq!(draw.input("moirai_draw")["session"], session);
        answer(draw, r#"{"facts":[]}"#);
    }
    run.success(LIMIT);

    let seat = open();
    let rows = seat.read("moirai", &owner, 0, 10).await.unwrap();
    let kinds: Vec<_> = rows.iter().map(|r| r.proposal.kind.as_str()).collect();
    assert_eq!(kinds, ["draft", "memory", "memory", "memory"]);
    let memory: Value = serde_json::from_str(&rows[1].proposal.body.0).unwrap();
    assert_eq!(memory["facts"][0]["quote"], SEED);
    let worker = Moirai::new(seat, "fixture".into(), String::new()).with_past(past);
    assert!(worker.next(&owner, At(0)).await.unwrap().is_none());
}

#[test]
fn killed_private_send_has_no_receipt() {
    for memory in [Memory::Mind, Memory::Legacy] {
        killed_private_send(memory);
    }
}

fn killed_private_send(memory: Memory) {
    let dir = seed();
    let (mut run, _server, _draw) = concurrent(dir.path(), "killed", (memory, true));
    run.child.kill().unwrap();
    assert!(!run.child.wait().unwrap().success());
    let files = psyche_runtime::drive::receipts::FileReceipts::at(dir.path().join("sessions"));
    let owner = Owner::new("psyche", "local", "core").unwrap();
    let report = files.read(&owner).unwrap();
    assert!(report.attempts.is_empty());
    assert_eq!(report.damaged, 0);
}

#[test]
fn failed_private_request_preserves_successful_conversation() {
    for memory in [Memory::Mind, Memory::Legacy] {
        failed_private_request(memory);
    }
}

fn failed_private_request(memory: Memory) {
    let dir = seed();
    let (run, _server, draw) = concurrent(dir.path(), "next", (memory, true));
    draw.reply(
        "400 Bad Request",
        "application/json",
        r#"{"error":{"type":"invalid_request_error"}}"#,
    );
    let stderr = run.success(LIMIT);
    assert!(
        stderr.contains("moirai could not finish its step"),
        "{stderr}"
    );
}

#[test]
fn riya_defers_pending_memory_across_restart_without_charging_chat_to_its_cap() {
    for memory in [Memory::Mind, Memory::Legacy] {
        riya_defers_pending_memory(memory);
    }
}

fn chosen(memory: Memory) -> Command {
    let mut command = support::binary();
    memory.select(&mut command);
    command
}

fn riya_defers_pending_memory(selected: Memory) {
    let dir = seed();
    let root = dir.path();
    let key = root.join("test-key");
    std::fs::write(&key, "fixture-only-credential").unwrap();
    let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    server.set_nonblocking(true).unwrap();
    let start = || Run {
        root: root.into(),
        child: chosen(selected)
            .current_dir(root.join("work"))
            .env("PSYCHE_HOME", root)
            .env("PSYCHE_FORMAT", "openai-responses")
            .env("PSYCHE_GATEWAY", "RIYA")
            .env("RIYA_ACCOUNT", "fixture")
            .env("PSYCHE_BACKGROUND_MODEL", "small")
            .env("PSYCHE_BACKGROUND_TOKENS", "10")
            .env(
                "ICARUS_BASE_URL",
                format!("http://{}/v1", server.local_addr().unwrap()),
            )
            .env("ICARUS_API_KEY", format!("RIYA_FILE:{}", key.display()))
            .args([
                "run",
                "--model",
                "interactive",
                "--session",
                "limited",
                "--engines",
                "moirai",
                "--wait-engines",
                "Hello",
            ])
            .stdin(Stdio::null())
            .stdout(std::fs::File::create(root.join("stdout")).unwrap())
            .stderr(std::fs::File::create(root.join("stderr")).unwrap())
            .spawn()
            .unwrap(),
    };
    let answer = |request: Request, model: &str, text: &str| {
        assert_eq!(request.body["model"], model);
        let data = json!({"model":model,"choices":[{"index":0,"delta":{"content":text},"finish_reason":"stop"}],
            "usage":{"prompt_tokens":8,"prompt_tokens_details":{"cached_tokens":5},"completion_tokens":2,"cost":0.000001}});
        request.reply(
            "200 OK",
            "text/event-stream",
            &format!("data: {data}\n\ndata: [DONE]\n\n"),
        );
    };
    let run = start();
    let mut chat = Request::accept(&server);
    let mut memory = Request::accept(&server);
    if !chat.body["response_format"].is_null() {
        std::mem::swap(&mut chat, &mut memory);
    }
    assert_eq!(
        memory.body["response_format"]["json_schema"]["name"],
        selected.draw()
    );
    answer(chat, "interactive", "DONE");
    answer(memory, "small", selected.nothing());
    let deferred = |run: Run| {
        let stderr = run.success(LIMIT);
        assert!(
            stderr.contains("deferred by background budget (Tokens)"),
            "{stderr}"
        );
        assert!(!stderr.contains("missing"), "{stderr}");
    };
    deferred(run);
    let resumed = start();
    answer(Request::accept(&server), "interactive", "DONE");
    deferred(resumed);
    assert_eq!(server.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    let files = psyche_runtime::drive::receipts::FileReceipts::at(root.join("sessions"));
    let owner = Owner::new("psyche", "local", "core").unwrap();
    let report = files.read(&owner).unwrap();
    assert_eq!(report.attempts.len(), 1);
    assert_eq!(report.attempts[0].receipt.model, "small");
}

/// A year of daily use. The index starts empty in every process, so the first
/// message must not wait on work that grows faster than the history.
#[tokio::test]
async fn a_home_with_many_sessions_still_answers_and_recalls() {
    let dir = seed();
    let root = dir.path();
    let from = Sessions::at(root.join("sessions"));
    let owner = Owner::new("psyche", "local", "core").unwrap();
    let key = |name: String| psyche_types::SessionKey {
        owner: owner.clone(),
        name,
    };
    let first = from.entries(&key("seed".into())).unwrap().items;
    let gate = psyche_permission::Gate::new(Box::new(Refuse));
    for i in 0..300 {
        let key = key(format!("day-{i}"));
        let file = from.create(&key).unwrap();
        let mut session =
            psyche_record::Session::open(key.clone(), psyche_types::RunId(1), &gate, file)
                .await
                .unwrap();
        let mut entries: Vec<_> = first.iter().map(|i| i.event.clone()).collect();
        for entry in &mut entries {
            match entry {
                psyche_types::Entry::Opened(o) => o.affinity = key.clone(),
                psyche_types::Entry::Words(m) => m.text = format!("Walk {i} was calm."),
                _ => {}
            }
        }
        session.record_batch(entries).await.unwrap();
    }
    assert_eq!(from.ended(&owner).await.unwrap().len(), 301);

    let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    server.set_nonblocking(true).unwrap();
    let url = format!("http://{}/v1", server.local_addr().unwrap());
    let run = Run::start(
        root,
        &url,
        "today",
        "moirai",
        (Memory::Mind, false),
        "Where is my orchard?",
    );
    let chat = loop {
        let request = Request::accept(&server);
        if request.body["text"]["format"].is_null() {
            break request;
        }
    };
    assert!(chat.body["input"].to_string().contains("Bristol"));
    chat.answer("DONE");
    run.success(LIMIT);
}

struct Refuse;
impl psyche_permission::Rules for Refuse {
    fn may(&self, _: &psyche_types::SessionKey, _: &psyche_types::Call, _: bool) -> Option<bool> {
        Some(false)
    }
}
