// SPDX-License-Identifier: AGPL-3.0-only
#[path = "common/session.rs"]
mod session;
use psys_outlets::{
    BoxFuture,
    commit::{Claim, Claimed, Commit, Committed, Proposal, Record, RecordReader, Step, StepKey},
    model::{Answering, Model},
    store::StoreError,
};
use psys_permission::{Gate, Rules};
use psys_runtime::{
    EventKind, How, Icarus, Live, Parts, SessionSeat, Stopped, delegate_tool, drive::seat::FileSeat,
};
use psys_session_journal::FileStore;
use psys_types::*;
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{Notify, mpsc, oneshot};

const WORDS: &str = "blue-orchid-237";
const LIMIT: Duration = Duration::from_secs(10);
const FORMATS: [Format; 2] = [Format::Messages, Format::Responses];

struct AllowChild(bool);
impl Rules for AllowChild {
    fn may(&self, _: &SessionKey, call: &Call, yes: bool) -> Option<bool> {
        (self.0 || yes).then_some(call.act.kind == Kind::Child)
    }
}

struct Reply(std::vec::IntoIter<Piece>);
impl Answering for Reply {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async { self.0.next().map(Ok) })
    }
}

struct SendPoint {
    body: Value,
    reply: oneshot::Sender<Vec<Piece>>,
}

impl SendPoint {
    fn messages(&self) -> &[Value] {
        self.body
            .get("messages")
            .unwrap_or(&self.body["input"])
            .as_array()
            .unwrap()
    }

    fn answer(self, text: &str) {
        self.reply
            .send(vec![Piece::Text(text.into()), Piece::End(Stop::Done)])
            .unwrap();
    }
}

struct Script(Format, mpsc::UnboundedSender<SendPoint>);
impl Model for Script {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        let account = psys_outlets::wire::affinity(request, b"runtime-tests");
        psys_outlets::wire::wire(request, self.0, &account)
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async move {
            let body = serde_json::from_slice(&wire.bytes).unwrap();
            let (reply, wait) = oneshot::channel();
            self.1.send(SendPoint { body, reply }).unwrap();
            Ok(Box::new(Reply(wait.await.unwrap().into_iter())) as Box<dyn Answering>)
        })
    }
}

fn key() -> SessionKey {
    SessionKey {
        owner: Owner::new("atlas", "reader", "guide").unwrap(),
        name: "parent".into(),
    }
}

// In a new session, say returns the journal sequence of the original Words.
fn source(id: MessageId) -> SourceRef {
    let key = key();
    let identity = json!({
        "product": key.owner.product(),
        "person": key.owner.person(),
        "agent": key.owner.agent(),
        "name": key.name,
    });
    SourceRef {
        id: format!("line/{identity}/{}/0", id.0),
        revision: 1,
    }
}

async fn open(
    dir: &tempfile::TempDir,
    format: Format,
) -> (Live, mpsc::UnboundedReceiver<SendPoint>) {
    open_with_policy(dir, format, true).await
}

async fn open_with_policy(
    dir: &tempfile::TempDir,
    format: Format,
    standing: bool,
) -> (Live, mpsc::UnboundedReceiver<SendPoint>) {
    let seat = FileSeat::open(dir.path().join("seat")).unwrap();
    open_parts(dir, format, standing, How::Create, |parts| {
        parts.seat = Some(Arc::new(seat));
    })
    .await
}

async fn open_parts(
    dir: &tempfile::TempDir,
    format: Format,
    standing: bool,
    how: How,
    fill: impl FnOnce(&mut Parts),
) -> (Live, mpsc::UnboundedReceiver<SendPoint>) {
    let root = dir.path().canonicalize().unwrap();
    let opening = Opening {
        affinity: key(),
        format,
        model: "script".into(),
        effort: "low".into(),
        thinking: None,
        max_output: 128,
        lane: Lane("survey".into()),
        fixed: "Survey routes.".into(),
        tail: String::new(),
        shape: None,
        parent: None,
        tools: vec![delegate_tool()],
        grant: ChildGrant {
            folder: root.to_str().unwrap().into(),
            tools: vec!["delegate".into()],
            limits: Limits {
                turns: 6,
                retries: 1,
                deaths: 1,
                all_deaths: 2,
                ms: 30_000,
            },
        },
    };
    let (send, sends) = mpsc::unbounded_channel();
    let mut parts = Parts::new(
        Arc::new(Script(format, send)),
        Gate::new(Box::new(AllowChild(standing))),
        move |key| {
            FileStore::open(root.join(&key.name)).map_err(|e| StoreError::Unsure(e.to_string()))
        },
    );
    fill(&mut parts);
    let live = Icarus::new(parts)
        .open(key(), opening, how, None)
        .await
        .unwrap();
    (live, sends)
}

async fn finish(live: Live, last: SendPoint) {
    let mut events = live.events();
    let mut resets = Vec::new();
    last.answer("finished");
    loop {
        match events.recv().await.unwrap().kind {
            EventKind::Used(r) => resets.push(r.reset),
            EventKind::Failure(e) => panic!("{e}"),
            EventKind::Unread { id, .. } => panic!("unexpected unread message {id:?}"),
            EventKind::Ended { answer, .. } => {
                assert_eq!(answer.as_deref(), Some("finished"));
                break;
            }
            _ => {}
        }
    }
    assert_eq!(resets[0], None);
    assert_eq!(resets[1], Some(Reset::Withdrawn));
    assert!(resets[2..].iter().all(Option::is_none));
    live.close().await.unwrap();
}

async fn unread(format: Format) {
    let dir = tempfile::tempdir().unwrap();
    let (live, mut sends) = open(&dir, format).await;
    live.say("begin", Delivery::Immediate).await.unwrap();
    let first = sends.recv().await.unwrap();
    assert_eq!(first.messages()[0]["content"][0]["text"], "begin");
    let queued = live.say(WORDS, Delivery::Boundary).await.unwrap();
    live.say("continue", Delivery::Boundary).await.unwrap();
    live.forget(source(queued)).await.unwrap();
    first.answer("ready");

    let next = sends.recv().await.unwrap();
    assert!(!next.body.to_string().contains(WORDS));
    let last = next.messages().last().unwrap();
    assert_eq!(last["role"], "user");
    assert_eq!(last["content"][0]["text"], "[withdrawn by the user]");
    next.answer("acknowledged");
    let next = sends.recv().await.unwrap();
    assert!(!next.body.to_string().contains(WORDS));
    let last = next.messages().last().unwrap();
    assert_eq!(last["role"], "user");
    assert_eq!(last["content"][0]["text"], "continue");
    finish(live, next).await;
}

#[tokio::test]
async fn forgetting_unread_words_keeps_the_next_boundary_message() {
    for format in FORMATS {
        tokio::time::timeout(Duration::from_secs(10), unread(format))
            .await
            .unwrap_or_else(|_| panic!("{format:?} unread withdrawal timed out"));
    }
}

#[tokio::test]
async fn an_unconfirmed_withdrawal_stops_an_active_run() {
    let dir = tempfile::tempdir().unwrap();
    let (live, mut sends) = open(&dir, Format::Messages).await;
    let id = live.say(WORDS, Delivery::Immediate).await.unwrap();
    let pending = sends.recv().await.unwrap();
    std::fs::create_dir(dir.path().join("seat.pending")).unwrap();
    assert!(live.forget(source(id)).await.is_err());
    let cause = live.close().await.unwrap_err();
    assert!(cause.to_string().contains("Mnemosyne"));
    assert!(pending.reply.is_closed());
    assert!(sends.try_recv().is_err());
}

async fn in_flight(format: Format, copy: bool) {
    let dir = tempfile::tempdir().unwrap();
    let (live, mut sends) = open(&dir, format).await;
    let id = live.say(WORDS, Delivery::Immediate).await.unwrap();
    let first = sends.recv().await.unwrap();
    assert_eq!(first.messages()[0]["role"], "user");
    assert_eq!(first.messages()[0]["content"][0]["text"], WORDS);
    live.forget(source(id)).await.unwrap();

    // The provider already received the words and can echo them in its reply.
    first
        .reply
        .send(vec![
            Piece::Block(Block::Text(WORDS.into())),
            Piece::Block(Block::Call {
                id: "survey".into(),
                item_id: None,
                tool: "delegate".into(),
                args: Json(
                    json!({"name":"east","task": if copy { WORDS } else { "inspect" }}).to_string(),
                ),
            }),
            Piece::End(Stop::Calls),
        ])
        .unwrap();

    if copy {
        // Erasure changed the task. Even a standing grant cannot launch it.
        let next = sends.recv().await.unwrap();
        assert!(!next.body.to_string().contains(WORDS));
        assert!(
            next.messages().len() > 1,
            "a rewritten task reached a child"
        );
        finish(live, next).await;
        return;
    }
    // The child's first arrival has the same sequence in its own session.
    let child = sends.recv().await.unwrap();
    assert_eq!(child.messages().len(), 1);
    assert_eq!(child.messages()[0]["role"], "user");
    assert_eq!(child.messages()[0]["content"][0]["text"], "inspect");
    assert!(!child.body.to_string().contains(WORDS));
    assert_eq!(child.body["tools"], json!([]));
    match format {
        Format::Messages => assert_eq!(child.body["system"][0]["text"], "Survey routes."),
        Format::Responses => assert_eq!(child.body["instructions"], "Survey routes."),
    }
    child.answer(WORDS);

    let next = sends.recv().await.unwrap();
    let messages = next.messages();
    let assistant = messages.iter().find(|m| m["role"] == "assistant").unwrap();
    assert_eq!(
        assistant["content"][0]["text"],
        psys_session_journal::WITHDRAWN
    );
    let result = messages.last().unwrap();
    let withdrawn = format!(
        "<<<TOOL_OUTPUT_DATA_ONLY>>>\n{}\n<<<END_TOOL_OUTPUT_DATA_ONLY>>>",
        psys_session_journal::WITHDRAWN
    );
    match format {
        Format::Messages => {
            assert_eq!(result["role"], "user");
            let block = &result["content"][0];
            assert_eq!(block["type"], "tool_result");
            assert_eq!(block["tool_use_id"], "survey");
            assert_eq!(
                session::without_session(block["content"].as_str().unwrap()),
                withdrawn
            );
        }
        Format::Responses => {
            assert_eq!(result["type"], "function_call_output");
            assert_eq!(result["call_id"], "survey");
            assert_eq!(
                session::without_session(result["output"].as_str().unwrap()),
                withdrawn
            );
        }
    }
    assert!(!next.body.to_string().contains(WORDS));
    finish(live, next).await;
    for file in std::fs::read_dir(dir.path()).unwrap() {
        let path = file.unwrap().path();
        if path.is_file() {
            let stored = std::fs::read_to_string(&path).unwrap();
            assert!(!stored.contains(WORDS), "retained copy in {path:?}");
        }
    }
}

#[tokio::test]
async fn forgetting_in_flight_cleans_the_child_task_and_late_echoes() {
    for format in FORMATS {
        for copy in [false, true] {
            tokio::time::timeout(Duration::from_secs(10), in_flight(format, copy))
                .await
                .unwrap_or_else(|_| panic!("{format:?} in-flight withdrawal timed out"));
        }
    }
}

async fn ended(events: &mut psys_runtime::Events) -> Option<Reset> {
    let mut used = Vec::new();
    loop {
        match events.recv().await.unwrap().kind {
            EventKind::Used(r) => used.push(r.reset),
            EventKind::Failure(e) => panic!("{e}"),
            EventKind::Ended { .. } => {
                assert_eq!(used.len(), 1);
                return used[0];
            }
            _ => {}
        }
    }
}

#[tokio::test]
async fn an_inflight_reset_only_acknowledges_its_own_withdrawals() {
    for format in FORMATS {
        let dir = tempfile::tempdir().unwrap();
        let (live, mut sends) = open(&dir, format).await;
        let mut events = live.events();
        let a = live.say(WORDS, Delivery::Immediate).await.unwrap();
        sends.recv().await.unwrap().answer("done");
        assert_eq!(ended(&mut events).await, None);
        live.forget(source(a)).await.unwrap();
        let b = live.say("silver lake", Delivery::Immediate).await.unwrap();
        let second = sends.recv().await.unwrap();
        assert!(second.body.to_string().contains("silver lake"));
        live.forget(source(b)).await.unwrap();
        second.answer("done");
        assert_eq!(ended(&mut events).await, Some(Reset::Withdrawn));
        for (prompt, reset) in [("third", Some(Reset::Withdrawn)), ("fourth", None)] {
            live.say(prompt, Delivery::Immediate).await.unwrap();
            let send = sends.recv().await.unwrap();
            assert_eq!(
                send.body
                    .to_string()
                    .matches("[withdrawn by the user]")
                    .count(),
                2
            );
            send.answer("done");
            assert_eq!(ended(&mut events).await, reset);
        }
        live.close().await.unwrap();
    }
}

#[tokio::test]
async fn a_running_child_loses_its_task_only_with_the_source_of_that_task() {
    for (format, concerned) in FORMATS.into_iter().flat_map(|f| [(f, true), (f, false)]) {
        let dir = tempfile::tempdir().unwrap();
        let (live, mut sends) = open(&dir, format).await;
        let id = live.say("east", Delivery::Immediate).await.unwrap();
        let call = |tool: &str, args: Value| {
            vec![
                Piece::Block(Block::Call {
                    id: "inspect".into(),
                    item_id: None,
                    tool: tool.into(),
                    args: Json(args.to_string()),
                }),
                Piece::End(Stop::Calls),
            ]
        };
        sends
            .recv()
            .await
            .unwrap()
            .reply
            .send(call(
                "delegate",
                json!({"name":"scout","task":"inspect east"}),
            ))
            .unwrap();
        let child = sends.recv().await.unwrap();
        assert!(child.body.to_string().contains("inspect east"));
        // A new message wakes the parent beside its child.
        let (gone, parent) = if concerned {
            (id, None)
        } else {
            let other = live.say(WORDS, Delivery::Boundary).await.unwrap();
            (other, sends.recv().await)
        };
        live.forget(source(gone)).await.unwrap();
        child.reply.send(call("unavailable", json!({}))).unwrap();
        let retry = tokio::time::timeout(Duration::from_secs(5), sends.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(retry.body["tools"], json!([]));
        assert_eq!(retry.body.to_string().contains("inspect east"), !concerned);
        assert!(!retry.body.to_string().contains(WORDS));
        retry.answer("done");
        match parent {
            None => finish(live, sends.recv().await.unwrap()).await,
            Some(_) => live.close().await.unwrap(),
        }
    }
}

#[tokio::test]
async fn late_deltas_are_checked_as_one_reply_before_publication() {
    for format in FORMATS {
        let dir = tempfile::tempdir().unwrap();
        let (live, mut sends) = open(&dir, format).await;
        let mut events = live.events();
        let id = live.say(WORDS, Delivery::Immediate).await.unwrap();
        let first = sends.recv().await.unwrap();
        live.forget(source(id)).await.unwrap();
        first
            .reply
            .send(vec![
                Piece::Text("I heard blue-".into()),
                Piece::Text("orchid-237.\n".into()),
                Piece::End(Stop::Done),
            ])
            .unwrap();
        let mut preview = String::new();
        loop {
            match events.recv().await.unwrap().kind {
                EventKind::Text(text) => preview.push_str(&text),
                EventKind::Failure(e) => panic!("{e}"),
                EventKind::Ended { answer, .. } => {
                    assert_eq!(answer.unwrap(), "I heard [withdrawn by the user].\n");
                    break;
                }
                _ => {}
            }
        }
        assert!(!preview.contains(WORDS));
        live.close().await.unwrap();
        assert!(
            !std::fs::read_to_string(dir.path().join(key().name))
                .unwrap()
                .contains(WORDS)
        );
    }
}

#[tokio::test]
async fn a_pending_yes_cannot_launch_a_rewritten_child_task() {
    let dir = tempfile::tempdir().unwrap();
    let (live, mut sends) = open_with_policy(&dir, Format::Responses, false).await;
    let mut events = live.events();
    let id = live.say(WORDS, Delivery::Immediate).await.unwrap();
    sends
        .recv()
        .await
        .unwrap()
        .reply
        .send(vec![
            Piece::Block(Block::Call {
                id: "review".into(),
                item_id: None,
                tool: "delegate".into(),
                args: Json(json!({"name":"critic", "task":format!("inspect {WORDS}")}).to_string()),
            }),
            Piece::End(Stop::Calls),
        ])
        .unwrap();
    let question = loop {
        match events.recv().await.unwrap().kind {
            EventKind::Question { id, call, .. } => {
                assert!(call.args.contains(WORDS));
                break id;
            }
            EventKind::Failure(e) => panic!("{e}"),
            _ => {}
        }
    };
    live.forget(source(id)).await.unwrap();
    live.answer(question, psys_runtime::Decision::Yes)
        .await
        .unwrap();
    let next = sends.recv().await.unwrap();
    assert!(
        next.messages().len() > 1,
        "a rewritten task reached a child"
    );
    assert!(!next.body.to_string().contains(WORDS));
    finish(live, next).await;
}

type Stall = fn(&[SourceRef], usize) -> bool;

/// Real storage whose matching reads never return until it is freed.
struct StallingSeat {
    seat: FileSeat,
    stall: Mutex<Option<Stall>>,
    stalled: Notify,
}

impl StallingSeat {
    fn open(dir: &tempfile::TempDir) -> Arc<Self> {
        Arc::new(Self {
            seat: FileSeat::open(dir.path().join("seat")).unwrap(),
            stall: Mutex::new(None),
            stalled: Notify::new(),
        })
    }
    fn stall(&self, at: Stall) {
        *self.stall.lock().unwrap() = Some(at);
    }
    fn free(&self) {
        *self.stall.lock().unwrap() = None;
    }
    async fn wait(&self) {
        tokio::time::timeout(LIMIT, self.stalled.notified())
            .await
            .expect("no read stalled");
    }
    fn stalls(&self, sources: &[SourceRef], limit: usize) -> bool {
        let stalls = self
            .stall
            .lock()
            .unwrap()
            .is_some_and(|at| at(sources, limit));
        if stalls {
            self.stalled.notify_one();
        }
        stalls
    }
}

impl SessionSeat for StallingSeat {
    fn withdraw_source<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<(), Unsure>> {
        self.seat.withdraw_source(id)
    }
}

impl RecordReader for StallingSeat {
    fn fallen<'a>(
        &'a self,
        sources: &'a [SourceRef],
    ) -> BoxFuture<'a, Result<Vec<SourceRef>, Unsure>> {
        if self.stalls(sources, 0) {
            return Box::pin(std::future::pending());
        }
        self.seat.fallen(sources)
    }
    fn fallen_since<'a>(
        &'a self,
        after: u64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<(u64, SourceRef)>, Unsure>> {
        if self.stalls(&[], limit) {
            return Box::pin(std::future::pending());
        }
        self.seat.fallen_since(after, limit)
    }
    fn read<'a>(
        &'a self,
        engine: &'a str,
        owner: &'a Owner,
        after: u64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<Record>, Unsure>> {
        self.seat.read(engine, owner, after, limit)
    }
    fn done<'a>(
        &'a self,
        engine: &'a str,
        owner: &'a Owner,
        after: u64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<(u64, StepKey)>, Unsure>> {
        self.seat.done(engine, owner, after, limit)
    }
}

impl Commit for StallingSeat {
    fn claim<'a>(
        &'a self,
        step: Step,
        now: At,
        hold_ms: u64,
        max_tries: u8,
    ) -> BoxFuture<'a, Result<Claimed, Unsure>> {
        self.seat.claim(step, now, hold_ms, max_tries)
    }
    fn release<'a>(&'a self, claim: Claim) -> BoxFuture<'a, Result<(), Unsure>> {
        self.seat.release(claim)
    }
    fn commit<'a>(
        &'a self,
        claim: Claim,
        proposals: Vec<Proposal>,
    ) -> BoxFuture<'a, Result<Committed, Unsure>> {
        self.seat.commit(claim, proposals)
    }
    fn stop<'a>(&'a self, engine: &'a str) -> BoxFuture<'a, Result<u64, Unsure>> {
        self.seat.stop(engine)
    }
    fn start<'a>(&'a self, engine: &'a str) -> BoxFuture<'a, Result<u64, Unsure>> {
        self.seat.start(engine)
    }
}

/// The health check asks for one row. Only the rewrite asks for a page.
fn rewrite(_: &[SourceRef], limit: usize) -> bool {
    limit > 1
}

fn journals(dir: &tempfile::TempDir) -> String {
    std::fs::read_dir(dir.path())
        .unwrap()
        .map(|file| file.unwrap().path())
        .filter(|path| path.is_file())
        .map(|path| std::fs::read_to_string(path).unwrap())
        .collect()
}

/// A session that answered words which another session then withdrew.
async fn withdrawn_elsewhere(
    dir: &tempfile::TempDir,
    seat: &Arc<StallingSeat>,
) -> (Live, mpsc::UnboundedReceiver<SendPoint>) {
    let (live, mut sends) = open_parts(dir, Format::Messages, true, How::Create, |parts| {
        parts.seat = Some(seat.clone());
    })
    .await;
    let mut events = live.events();
    let id = live.say(WORDS, Delivery::Immediate).await.unwrap();
    sends.recv().await.unwrap().answer("ready");
    ended(&mut events).await;
    seat.withdraw_source(&source(id).id).await.unwrap();
    (live, sends)
}

/// The next request finishes what the stop left out.
async fn resumes_erasure(
    dir: &tempfile::TempDir,
    live: Live,
    mut sends: mpsc::UnboundedReceiver<SendPoint>,
) {
    let mut events = live.events_after(u64::MAX);
    live.say("next", Delivery::Immediate).await.unwrap();
    let next = tokio::time::timeout(LIMIT, sends.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(!next.body.to_string().contains(WORDS));
    assert!(!journals(dir).contains(WORDS), "the erasure never resumed");
    next.answer("done");
    ended(&mut events).await;
    live.close().await.unwrap();
}

#[tokio::test]
async fn the_next_turn_finishes_an_erasure_that_a_stop_interrupted() {
    let dir = tempfile::tempdir().unwrap();
    let seat = StallingSeat::open(&dir);
    let (live, sends) = withdrawn_elsewhere(&dir, &seat).await;
    seat.stall(rewrite);
    live.say("second", Delivery::Immediate).await.unwrap();
    seat.wait().await;
    assert_eq!(live.stop().await.unwrap(), Stopped::Stopped);
    assert!(journals(&dir).contains(r#"\"kind\":\"withdrawn\""#));
    seat.free();
    resumes_erasure(&dir, live, sends).await;
}

#[tokio::test]
async fn a_stop_ends_the_wait_of_an_opening_that_says_it_waits() {
    for stall in [(|sources, _| !sources.is_empty()) as Stall, rewrite] {
        let dir = tempfile::tempdir().unwrap();
        let seat = StallingSeat::open(&dir);
        let (live, _) = withdrawn_elsewhere(&dir, &seat).await;
        live.close().await.unwrap();

        seat.stall(stall);
        let stop = Cancel::default();
        let said = stop.clone();
        // Stop only once the person has read the reason for the wait.
        let opening = open_parts(&dir, Format::Messages, true, How::Resume, |parts| {
            parts.seat = Some(seat.clone());
            parts.opening_stop = stop;
            parts.opening_waits = Some(Arc::new(move || said.cancel()));
        });
        let (live, sends) = tokio::time::timeout(LIMIT, opening).await.unwrap();
        assert_eq!(live.stop().await.unwrap(), Stopped::Stopped);
        seat.free();
        resumes_erasure(&dir, live, sends).await;
    }
}

#[tokio::test]
async fn a_stop_while_a_child_reopens_confirms_that_the_child_ended() {
    let dir = tempfile::tempdir().unwrap();
    let seat = StallingSeat::open(&dir);
    let fill = |parts: &mut Parts| parts.seat = Some(seat.clone());
    let (live, mut sends) = open_parts(&dir, Format::Messages, true, How::Create, fill).await;
    live.say("begin", Delivery::Immediate).await.unwrap();
    let call = Block::Call {
        id: "survey".into(),
        item_id: None,
        tool: "delegate".into(),
        args: Json(json!({"name":"east","task":"inspect"}).to_string()),
    };
    let first = sends.recv().await.unwrap();
    first
        .reply
        .send(vec![Piece::Block(call), Piece::End(Stop::Calls)])
        .unwrap();
    let _child = sends.recv().await.unwrap();
    live.close().await.unwrap();

    // Only the child asks about a line outside the parent session.
    seat.stall(|sources, _| sources.iter().any(|s| !s.id.contains(r#""name":"parent""#)));
    let (live, _sends) = open_parts(&dir, Format::Messages, true, How::Resume, fill).await;
    seat.wait().await;
    assert_eq!(live.stop().await.unwrap(), Stopped::Stopped);
    live.close().await.unwrap();
    let journals = journals(&dir);
    assert!(journals.contains(r#"\"how\":\"cut\""#), "{journals}");
    assert!(!journals.contains(r#"\"how\":\"unknown\""#));
}

/// A turn that says something beside a call, after reasoning nobody may see.
fn noted_turn(format: Format, words: &str) -> Vec<Piece> {
    let opaque = |raw: Value| {
        Piece::Block(Block::Opaque {
            provider: format.name().into(),
            model: "script".into(),
            raw: Json(raw.to_string()),
        })
    };
    let mut pieces = vec![Piece::Text(words.into())];
    pieces.extend(match format {
        Format::Responses => [
            opaque(json!({"type":"reasoning","id":"rs_1",
                "summary":[{"type":"summary_text","text":"private thought"}]})),
            opaque(
                json!({"type":"message","role":"assistant","phase":"commentary","id":"msg_1",
                "content":[{"type":"output_text","text":words}]}),
            ),
        ],
        Format::Messages => [
            opaque(json!({"type":"thinking","thinking":"private thought","signature":"s"})),
            Piece::Block(Block::Text(words.into())),
        ],
    });
    pieces.extend([
        Piece::Block(Block::Call {
            id: "inspect".into(),
            item_id: None,
            tool: "unavailable".into(),
            args: Json("{}".into()),
        }),
        Piece::End(Stop::Calls),
    ]);
    pieces
}

#[tokio::test]
async fn words_beside_a_call_are_shown_before_the_answer_and_apart_from_it() {
    for (format, seated) in FORMATS.into_iter().flat_map(|f| [(f, true), (f, false)]) {
        let dir = tempfile::tempdir().unwrap();
        let (live, mut sends) = if seated {
            open(&dir, format).await
        } else {
            open_parts(&dir, format, true, How::Create, |_| {}).await
        };
        let mut events = live.events();
        live.say("begin", Delivery::Immediate).await.unwrap();
        let first = sends.recv().await.unwrap();
        first
            .reply
            .send(noted_turn(format, "Reading the map first."))
            .unwrap();
        // The next request is held, so the note arrives while the run goes on.
        let next = sends.recv().await.unwrap();
        let mut seen = Vec::new();
        while !matches!(seen.last(), Some(EventKind::ToolEnded { .. })) {
            seen.push(events.recv().await.unwrap().kind);
        }
        let notes: Vec<_> = seen
            .iter()
            .filter_map(|e| match e {
                EventKind::Progress { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(notes, ["Reading the map first."], "{seen:?}");
        assert!(!format!("{seen:?}").contains("private thought"));
        // With a seat no unchecked text may appear while a run goes on.
        let streamed = seen.iter().any(|e| matches!(e, EventKind::Text(_)));
        assert_eq!(streamed, !seated, "{seen:?}");

        next.answer("Finished.");
        let mut text = String::new();
        loop {
            match events.recv().await.unwrap().kind {
                EventKind::Text(piece) => text += &piece,
                EventKind::Progress { text } => panic!("a second note: {text}"),
                EventKind::Ended { answer, .. } => {
                    assert_eq!(answer.as_deref(), Some("Finished."));
                    break;
                }
                _ => {}
            }
        }
        assert_eq!(text, "Finished.");
        let mut replay = live.events_after(0);
        live.close().await.unwrap();
        let mut notes = 0;
        while let Some(event) = replay.recv().await {
            notes += usize::from(matches!(event.kind, EventKind::Progress { .. }));
        }
        assert_eq!(notes, 1);
    }
}

#[tokio::test]
async fn a_withdrawal_removes_its_words_from_a_note_that_was_shown() {
    for format in FORMATS {
        let dir = tempfile::tempdir().unwrap();
        let (live, mut sends) = open(&dir, format).await;
        let id = live.say(WORDS, Delivery::Immediate).await.unwrap();
        let first = sends.recv().await.unwrap();
        let note = format!("Looking for {WORDS} now.");
        first.reply.send(noted_turn(format, &note)).unwrap();
        let _held = sends.recv().await.unwrap();
        live.forget(source(id)).await.unwrap();
        let mut late = sends.recv().await.unwrap();
        // The request in flight is replaced once the source is gone.
        while let Ok(next) = sends.try_recv() {
            late = next;
        }
        late.answer("Done.");
        let mut events = live.events_after(0);
        let mut notes = Vec::new();
        loop {
            match events.recv().await.unwrap().kind {
                EventKind::Progress { text } => notes.push(text),
                EventKind::Failure(e) => panic!("{e}"),
                EventKind::Ended { .. } => break,
                _ => {}
            }
        }
        assert_eq!(notes.len(), 1);
        assert!(!notes[0].contains(WORDS), "{notes:?}");
        live.close().await.unwrap();
    }
}
