// SPDX-License-Identifier: AGPL-3.0-only
mod support;

use psys_cognition::mind::{engine::kind, recall::MemoryView};
use psys_cognition::moirai::Moirai;
use psys_outlets::commit::RecordReader;
use psys_outlets::{past::Past, run::Worker};
use psys_runtime::drive::seat::FileSeat;
use psys_session_journal::Sessions;
use psys_types::{At, Owner};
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
        let stream = loop {
            match server.accept() {
                Ok((stream, _)) => break stream,
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline, "missing gateway request");
                    thread::sleep(Duration::from_millis(5));
                }
                Err(e) => panic!("{e}"),
            }
        };
        Self::read(stream).unwrap()
    }

    /// `None` if the run hung up, as it does on a call it no longer needs.
    fn read(mut stream: TcpStream) -> Option<Self> {
        stream.set_nonblocking(false).unwrap();
        stream.set_read_timeout(Some(LIMIT)).unwrap();
        stream.set_write_timeout(Some(LIMIT)).unwrap();
        let mut input = BufReader::new(&mut stream);
        let mut length = None;
        for line in input.by_ref().lines() {
            let line = line.ok()?;
            if line.is_empty() {
                break;
            }
            if let Some((key, value)) = line.split_once(':')
                && key.eq_ignore_ascii_case("content-length")
            {
                length = Some(value.trim().parse::<usize>().unwrap());
            }
        }
        let mut bytes = vec![0; length?];
        input.read_exact(&mut bytes).ok()?;
        let body = serde_json::from_slice(&bytes).unwrap();
        Some(Self { stream, body })
    }

    fn input(&self, stage: &str) -> Value {
        let format = &self.body["text"]["format"];
        assert_eq!(format["type"], "json_schema");
        assert_eq!(format["name"], stage);
        let text = &self.body["input"][0]["content"][0]["text"];
        serde_json::from_str(text.as_str().unwrap()).unwrap()
    }

    fn reply(self, status: &str, mime: &str, body: &str) {
        self.try_reply(status, mime, body).unwrap();
    }

    fn try_reply(mut self, status: &str, mime: &str, body: &str) -> std::io::Result<()> {
        write!(
            self.stream,
            "HTTP/1.1 {status}\r\nContent-Type: {mime}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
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

    // A paraphrase is published in the same step as its coverage.
    let kept = "The orchard is in Bristol.";
    let line = &pending["new"][0];
    assert_eq!(line["role"], "person");
    let claim = json!({"line":line["line"],"text":kept,"holder":line["speaker"],"kind":"fact"});
    let answer = |request: Request, text: &str| {
        request.reply("200 OK", "text/event-stream", &private_response(text));
    };
    answer(draw, &json!({"claims":[claim]}).to_string());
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
    let worker = psys::live::memory_engine(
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
    let files = psys_runtime::drive::receipts::FileReceipts::at(dir.path().join("sessions"));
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
    // The person learns which model it was and where to change it.
    assert!(
        stderr.contains("Background work uses deepseek-flash-latest.")
            && stderr.contains("set PSYCHE_BACKGROUND_MODEL to a model that is"),
        "{stderr}"
    );
}

#[test]
fn riya_memory_goes_on_after_a_restart_and_leaves_receipts() {
    for memory in [Memory::Mind, Memory::Legacy] {
        riya_keeps_learning(memory);
    }
}

fn chosen(memory: Memory) -> Command {
    let mut command = support::binary();
    memory.select(&mut command);
    command
}

fn riya_keeps_learning(selected: Memory) {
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
    let mut asked = 0;
    for _ in 0..2 {
        let before = asked;
        let mut run = start();
        while run.child.try_wait().unwrap().is_none() {
            let Ok((stream, _)) = server.accept() else {
                thread::sleep(Duration::from_millis(5));
                continue;
            };
            let request = Request::read(stream).unwrap();
            let format = &request.body["response_format"];
            if format.is_null() {
                answer(request, "interactive", "DONE");
            } else {
                assert_eq!(format["json_schema"]["name"], selected.draw());
                asked += 1;
                answer(request, "small", selected.nothing());
            }
        }
        let stderr = run.success(LIMIT);
        assert!(!stderr.contains("missing"), "{stderr}");
        assert!(asked > before, "memory stopped: {stderr}");
    }
    let files = psys_runtime::drive::receipts::FileReceipts::at(root.join("sessions"));
    let owner = Owner::new("psyche", "local", "core").unwrap();
    let report = files.read(&owner).unwrap();
    assert_eq!(report.attempts.len(), asked);
    for attempt in report.attempts {
        assert_eq!(attempt.receipt.model, "small");
    }
}

/// A year of daily use. The index starts empty in every process, so the first
/// message must not wait on work that grows faster than the history.
#[tokio::test]
async fn a_home_with_many_sessions_still_answers_and_recalls() {
    let dir = seed();
    let root = dir.path();
    let from = Sessions::at(root.join("sessions"));
    let owner = Owner::new("psyche", "local", "core").unwrap();
    let key = |name: String| psys_types::SessionKey {
        owner: owner.clone(),
        name,
    };
    let first = from.entries(&key("seed".into())).unwrap().items;
    let gate = psys_permission::Gate::new(Box::new(Refuse));
    for i in 0..300 {
        let key = key(format!("day-{i}"));
        let file = from.create(&key).unwrap();
        let mut session =
            psys_session_journal::Session::open(key.clone(), psys_types::RunId(1), &gate, file)
                .await
                .unwrap();
        let mut entries: Vec<_> = first.iter().map(|i| i.event.clone()).collect();
        for entry in &mut entries {
            match entry {
                psys_types::Entry::Opened(o) => o.affinity = key.clone(),
                psys_types::Entry::Words(m) => m.text = format!("Walk {i} was calm."),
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
impl psys_permission::Rules for Refuse {
    fn may(&self, _: &psys_types::SessionKey, _: &psys_types::Call, _: bool) -> Option<bool> {
        Some(false)
    }
}

mod compacted {
    use super::{FileSeat, MemoryView, Refuse, Sessions, kind};
    use psys_cognition::mind::{
        authority::Role,
        engine::{Engine, NAME},
        ports::{Item, Scope, View},
    };
    use psys_outlets::{
        commit::{Claimed, Commit, Committed, RecordReader},
        past::Past,
        run::{Asked, Todo, Worker},
    };
    use psys_session_journal::{Session, SummaryId, SummaryPage};
    use psys_types::*;
    use serde_json::{Value, json};
    use std::sync::Arc;

    const FIRST: &str = "I live in Bristol.";
    const SECOND: &str = "My sailboat is named Halcyon.";

    fn opening(key: &SessionKey) -> Entry {
        Entry::Opened(Box::new(Opening {
            affinity: key.clone(),
            format: Format::Messages,
            model: "offline".into(),
            effort: "none".into(),
            thinking: None,
            max_output: 1024,
            lane: Lane("chat".into()),
            fixed: String::new(),
            tail: String::new(),
            tools: vec![],
            shape: None,
            parent: None,
            grant: ChildGrant {
                folder: ".".into(),
                tools: vec![],
                limits: Limits {
                    turns: 2,
                    retries: 0,
                    deaths: 0,
                    all_deaths: 0,
                    ms: 1000,
                },
            },
        }))
    }

    fn shortened(cut: u64, summary: &str) -> Entry {
        Entry::Shortened(Shortened {
            cut,
            summary: summary.into(),
            from: vec![],
            notes: vec![],
            anchors: Anchors::default(),
            reason: "budget".into(),
            views: vec![],
            marked: false,
        })
    }

    async fn extract(engine: &Engine, seat: &FileSeat, owner: &Owner) -> Vec<Vec<String>> {
        let writer = Role::Past.writer(seat, owner);
        let mut batches = vec![];
        while let Some(todo) = engine.next(owner, At(1)).await.unwrap() {
            let Todo::Ask(step, runs) = todo else {
                panic!("expected extraction")
            };
            assert!(batches.len() < 2);
            let run = &runs.first;
            assert_eq!(run.label, "form_draw");
            let input: Value = serde_json::from_str(&run.input).unwrap();
            let lines = input["new"].as_array().unwrap();
            batches.push(
                lines
                    .iter()
                    .map(|l| l["text"].as_str().unwrap().to_owned())
                    .collect::<Vec<_>>(),
            );
            // Keep only the person's facts, never the tutorial.
            let claims: Vec<_> = lines
                .iter()
                .filter(|l| l["role"] == "person")
                .map(|l| json!({"line":l["line"], "kind":"fact", "holder":"Nia", "text":l["text"]}))
                .collect();
            let answer = Json(json!({"claims":claims}).to_string());
            let Claimed::Yours(lease) = writer.claim(step.clone(), At(1), 1000, 1).await.unwrap()
            else {
                panic!("expected a fresh extraction")
            };
            let reply = Asked {
                run,
                answer: &answer,
            };
            let rows = engine.read(&step, &[reply]).unwrap();
            assert!(matches!(
                writer.commit(lease, rows).await.unwrap(),
                Committed::Written(_)
            ));
        }
        batches
    }

    #[tokio::test]
    async fn extraction_tracks_summary_leaves_and_withdrawal_reaches_all_three_views() {
        let dir = tempfile::tempdir().unwrap();
        let sessions = Arc::new(Sessions::at(dir.path()));
        let key = SessionKey {
            owner: Owner::new("psyche", "Nia", "core").unwrap(),
            name: "voyage".into(),
        };
        let owner = &key.owner;
        let gate = psys_permission::Gate::new(Box::new(Refuse));
        let mut journal =
            Session::open(key.clone(), RunId(1), &gate, sessions.create(&key).unwrap())
                .await
                .unwrap();
        let tutorial = format!(
            "Cartography basics. {}",
            "Contour lines connect points of equal elevation. ".repeat(40)
        );
        let words = |id, text: &str| {
            Entry::Words(Message {
                id: MessageId(id),
                delivery: Delivery::Immediate,
                text: text.into(),
                files: vec![],
                speaker: None,
            })
        };
        let items = journal
            .record_batch(vec![
                opening(&key),
                words(1, FIRST),
                Entry::Placed(MessageId(1)),
                Entry::Answer {
                    request: 1,
                    attempt: 1,
                    answer: Answer {
                        blocks: vec![Block::Text(tutorial.clone())],
                        end: Some(Stop::Done),
                        native_stop: None,
                    },
                },
                shortened(4, "Bristol and maps"),
                words(2, SECOND),
                Entry::Placed(MessageId(2)),
                shortened(7, "Bristol, maps and Halcyon"),
                Entry::Ended {
                    why: "done".into(),
                    answer: None,
                },
            ])
            .await
            .unwrap();
        assert_eq!(sessions.ended(owner).await.unwrap().len(), 1);
        let first = journal.line_source(&items[1], 0);
        let second = journal.line_source(&items[5], 0);
        let seat = Arc::new(FileSeat::open(dir.path().join("engines.json")).unwrap());
        seat.start(NAME).await.unwrap();
        let view = Arc::new(MemoryView::default());
        let engine = Engine::new(
            seat.clone(),
            sessions.clone(),
            view.clone(),
            "offline".into(),
        );
        let batches = extract(&engine, &seat, owner).await;
        let records = seat.read(NAME, owner, 0, usize::MAX).await.unwrap();
        let claims: Vec<_> = records
            .iter()
            .filter(|r| r.proposal.kind == kind::CLAIM)
            .collect();
        assert_eq!(claims.len(), 2);
        assert_eq!(claims[0].proposal.made_from, std::slice::from_ref(&first));
        assert_eq!(claims[1].proposal.made_from, std::slice::from_ref(&second));
        let ids = [claims[0].seq, claims[1].seq];

        for withdrawn in [false, true] {
            if withdrawn {
                seat.withdraw(&second.id).unwrap();
                journal
                    .record(Entry::Withdrawn {
                        source: second.clone(),
                    })
                    .await
                    .unwrap();
            }
            engine.follow(owner, &Cancel::default()).await.unwrap();
            let expected = if withdrawn { 1 } else { 2 };
            let saved = seat.read(NAME, owner, 0, usize::MAX).await.unwrap();
            let live: Vec<_> = saved
                .iter()
                .filter(|r| r.proposal.kind == kind::CLAIM)
                .map(|r| r.seq)
                .collect();
            assert_eq!(live, ids[..expected]);
            let facts = view.claims(owner, &ids).await.unwrap();
            assert_eq!(facts.len(), expected);
            for (fact, (source, text)) in facts.iter().zip([(&first, FIRST), (&second, SECOND)]) {
                assert_eq!(fact.claim.text, text);
                assert_eq!(fact.claim.evidence[0].line, source.into());
            }

            let trace = sessions.entries(&key).unwrap().summary_trace();
            let root = trace.latest().unwrap();
            assert_eq!(root.text.contains("Halcyon"), !withdrawn);
            let added = SummaryId::Added(items[7].seq);
            assert_eq!(trace.expand(added, 0, 1).is_some(), !withdrawn);
            let Some(SummaryPage::Summaries(leaves)) = trace.expand(root.id, 0, 10) else {
                panic!("expected a summary tree")
            };
            assert_eq!(leaves.len(), expected);
            for (leaf, seqs) in leaves.iter().zip([&[2, 4][..], &[6]]) {
                let Some(SummaryPage::Messages(originals)) = trace.expand(leaf.id, 0, 10) else {
                    panic!("expected original messages")
                };
                assert_eq!(originals.iter().map(|m| m.seq).collect::<Vec<_>>(), seqs);
            }

            let search = |query| view.by_words(owner, query, Scope::default(), 10);
            let hits = search("cartography").await.unwrap();
            assert_eq!(hits.len(), 1);
            let Item::Said(source) = &hits[0].item else {
                panic!("expected a raw tutorial")
            };
            let context = view
                .lines(owner, std::slice::from_ref(source), 1)
                .await
                .unwrap();
            let texts: Vec<_> = context.iter().map(|l| l.text.as_str()).collect();
            assert_eq!(texts, [FIRST, &tutorial, SECOND][..expected + 1]);
            let boat = search("Halcyon").await.unwrap();
            if withdrawn {
                assert!(boat.is_empty());
            } else {
                assert!(boat.iter().any(|h| h.item == Item::Said((&second).into())));
            }
        }
        assert_eq!(batches.len(), 2, "expected one extraction per summary leaf");
        assert_eq!(batches[0], [FIRST, &tutorial]);
        assert_eq!(batches[1], [SECOND]);
    }

    #[tokio::test]
    async fn ten_short_turns_of_an_open_journal_wait_and_are_read_once_after_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let sessions = Arc::new(Sessions::at(dir.path()));
        let key = SessionKey {
            owner: Owner::new("psyche", "Nia", "core").unwrap(),
            name: "pantry".into(),
        };
        let owner = &key.owner;
        let gate = psys_permission::Gate::new(Box::new(Refuse));
        let store = sessions.create(&key).unwrap();
        let mut journal = Session::open(key.clone(), RunId(1), &gate, store)
            .await
            .unwrap();
        journal.record(opening(&key)).await.unwrap();
        let mut lines = vec![];
        for n in 1..=10 {
            journal.enter_run(&key, RunId(n), &gate).unwrap();
            let turn = vec![
                Entry::Words(Message {
                    id: MessageId(n),
                    delivery: Delivery::Immediate,
                    text: format!("Shelf {n} holds {n} jars."),
                    files: vec![],
                    speaker: None,
                }),
                Entry::Placed(MessageId(n)),
                Entry::Ended {
                    why: "done".into(),
                    answer: None,
                },
            ];
            // Several short runs can end in the same clock tick.
            let items = journal.record_batch_at(At(100), turn).await.unwrap();
            lines.push(journal.line_source(&items[0], 0));
        }
        let ended = sessions.ended(owner).await.unwrap();
        assert_eq!(ended.len(), 10);
        let last = ended[9].1;

        let seat = Arc::new(FileSeat::open(dir.path().join("engines.json")).unwrap());
        seat.start(NAME).await.unwrap();
        let engine = || {
            let talks = sessions.clone();
            let view = Arc::new(MemoryView::default());
            Engine::new(seat.clone(), sessions.clone(), view, "offline".into()).with_pause(
                1000,
                move |owner, session| {
                    let (owner, name) = (owner.clone(), session.to_owned());
                    talks.held(&SessionKey { owner, name }).unwrap()
                },
            )
        };
        let waiting = engine();
        assert!(waiting.next(owner, last).await.unwrap().is_none());
        let wake = waiting.wake_at(owner, last).await.unwrap();
        assert_eq!(wake, Some(At(last.0 + 1000)));
        drop(waiting);

        // The conversation is closed, so the next process does not wait.
        drop(journal);
        let reopened = engine();
        let batches = extract(&reopened, &seat, owner).await;
        assert_eq!(batches.len(), 1, "expected one extraction");
        assert_eq!(batches[0].len(), 10);
        let claims = || async {
            let rows = seat.read(NAME, owner, 0, usize::MAX).await.unwrap();
            let claims = rows.into_iter().filter(|r| r.proposal.kind == kind::CLAIM);
            claims
                .map(|r| r.proposal.made_from[0].clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(claims().await, lines);
        seat.withdraw(&lines[0].id).unwrap();
        assert!(extract(&engine(), &seat, owner).await.is_empty());
        assert_eq!(claims().await, lines[1..]);
    }
}

/// Answer whatever a run asks until it exits. Its conversation goes on once `ready`.
fn serve(server: &TcpListener, mut run: Run, ready: impl Fn() -> bool) -> Vec<(String, Value)> {
    let deadline = Instant::now() + 2 * LIMIT;
    let mut asked = vec![];
    let mut chat = None;
    while run.child.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "no exit after {asked:?}");
        if chat.is_some()
            && ready()
            && let Some(chat) = chat.take()
        {
            Request::answer(chat, "DONE");
        }
        let Ok((stream, _)) = server.accept() else {
            thread::sleep(Duration::from_millis(5));
            continue;
        };
        let Some(request) = Request::read(stream) else {
            continue;
        };
        let Some(label) = request.body["text"]["format"]["name"].as_str() else {
            chat = Some(request);
            continue;
        };
        let label = label.to_owned();
        // Lachesis asks its own questions, and no answer changes nothing.
        let input = match &*label {
            "form_draw" | "moirai_reading" => request.input(&label),
            _ => Value::Null,
        };
        let answer = match &*label {
            "form_draw" => {
                let lines = input["new"].as_array().unwrap().iter();
                let told = lines.filter(|line| line["text"].as_str().unwrap().starts_with("Mira"));
                let claims = told.map(|line| {
                    json!({"line":line["line"],"text":line["text"],"holder":line["speaker"],
                        "kind":"event","about":["Mira"]})
                });
                json!({"claims": claims.collect::<Vec<_>>()})
            }
            "moirai_reading" => json!({"readings":[{"about":["Mira"],
                "guess":"Mira may want a quieter life.","because":"The move.",
                "sources":[input["claims"][0]["id"]],"replaces":null}]}),
            _ => json!({}),
        };
        let answer = event(&answer.to_string());
        let sent = request.try_reply("200 OK", "text/event-stream", &answer);
        assert!(sent.is_ok() || input.is_null(), "{label}: {sent:?}");
        asked.push((label, input));
    }
    run.success(LIMIT);
    asked
}

/// Move every conversation into the past, as if nobody had come back since.
fn backdate(sessions: &Path, ms: u64) {
    use sha2::{Digest, Sha256};
    for owner in std::fs::read_dir(sessions).unwrap() {
        let owner = owner.unwrap().path();
        if !owner.is_dir() {
            continue;
        }
        for file in std::fs::read_dir(owner).unwrap() {
            let file = file.unwrap().path();
            if file.extension().is_none_or(|kind| kind != "jsonl") {
                continue;
            }
            let mut moved = String::new();
            for line in std::fs::read_to_string(&file).unwrap().lines() {
                const AT: &str = r#"\"at\":"#;
                let (body, _) = line.rsplit_once(r#","sha256":""#).unwrap();
                let mut parts = body.split(AT);
                let mut body = parts.next().unwrap().to_owned();
                for part in parts {
                    let end = part.find(|c: char| !c.is_ascii_digit()).unwrap();
                    let at: u64 = part[..end].parse().unwrap();
                    body += &format!("{AT}{}{}", at - ms, &part[end..]);
                }
                let sum = Sha256::digest(format!("{body}}}"));
                let sum = base16ct::lower::encode_string(&sum);
                moved += &format!("{body},\"sha256\":\"{sum}\"}}\n");
            }
            std::fs::write(file, moved).unwrap();
        }
    }
}

#[tokio::test]
async fn a_short_run_under_the_persons_name_is_reflected_on_by_the_next_one() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir(root.join("work")).unwrap();
    let sessions = root.join("sessions");
    let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    server.set_nonblocking(true).unwrap();
    let url = format!("http://{}/v1", server.local_addr().unwrap());
    let talk = |name: &str, text: &str, ready: &dyn Fn() -> bool| {
        let memory = (Memory::Mind, true);
        let run = Run::start(root, &url, name, "pieria,moirai", memory, text);
        serve(&server, run, ready)
    };
    let of = |asked: Vec<(String, Value)>, label: &str| -> Vec<Value> {
        let found = asked.into_iter().filter(|(one, _)| one == label);
        found.map(|(_, input)| input).collect()
    };
    talk("name", "Please call me Mira.", &|| true);
    for (name, text) in [
        ("flat", "Mira sold the flat in town."),
        ("coast", "Mira moved to the coast."),
    ] {
        let asked = talk(name, text, &|| true);
        assert!(asked.iter().all(|(label, _)| label != "moirai_reading"));
        let drawn = of(asked, "form_draw");
        assert_eq!(drawn[0]["new"][0]["speaker"], "Mira");
    }

    backdate(&sessions, 11 * 60 * 1_000);
    let page = r#"\"kind\":\"page\""#;
    let drawn = || {
        let kept = std::fs::read_to_string(sessions.join("engines.json")).unwrap();
        kept.contains(page)
    };
    assert!(!drawn());
    // The conversation is held until the page is there, so a second rest
    // cannot be what brought it.
    let asked = talk("later", "Hello", &drawn);
    let readings = of(asked, "moirai_reading");
    assert_eq!(readings.len(), 1);
    assert_eq!(readings[0]["claims"][0]["holder"], "Mira");

    let owner = Owner::new("psyche", "local", "core").unwrap();
    let seat = FileSeat::open(sessions.join("engines.json")).unwrap();
    let rows = seat.read("moirai", &owner, 0, usize::MAX).await.unwrap();
    let claims = rows.iter().filter(|row| row.proposal.kind == kind::CLAIM);
    let kinds: Vec<_> = claims
        .map(|row| serde_json::from_str::<Value>(&row.proposal.body.0).unwrap()["kind"].clone())
        .collect();
    assert_eq!(kinds, ["event", "event", "reading", "page"]);
}
