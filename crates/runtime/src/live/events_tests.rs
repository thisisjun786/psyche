// SPDX-License-Identifier: MIT
use super::*;
use crate::live::{Decision, Feed, How, Icarus, Live, Parts, SessionSeat, Status, Stopped};
use psyche_outlets::{
    BoxFuture, Store,
    commit::{Claim, Claimed, Commit},
    model::{Answering, Model},
    store::{Opened, StoreError, Writer},
};
use psyche_permission::{Gate, Rules};
use psyche_record::{Begun, Session, tools::*};
use psyche_types::{
    ActResult, Call, Cancel, ChildGrant, Delivery, Format, Json, Kind, Lane, Limits, ModelError,
    Opening, Owner, Piece, Request, RunId, SessionKey, SourceRef, Stop, Tool, Unsure, Wire,
};
use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, AtomicUsize, Ordering::SeqCst},
    },
    time::Duration,
};
use tokio::sync::Notify;
use tokio::time::timeout;

#[derive(Clone, Default)]
struct MemStore {
    lines: Arc<Mutex<Vec<Json>>>,
}

impl Store for MemStore {
    fn open<'a>(&'a self, k: SessionKey) -> BoxFuture<'a, Result<Opened, StoreError>> {
        let lines = self.lines.lock().unwrap().clone();
        Box::pin(async move {
            Ok(Opened {
                writer: Writer::issue(k, 1),
                lines,
                torn: false,
            })
        })
    }
    fn append<'a>(
        &'a self,
        _: &'a mut Writer,
        after: u64,
        lines: &'a [Json],
    ) -> BoxFuture<'a, Result<u64, StoreError>> {
        let mut buf = self.lines.lock().unwrap();
        assert_eq!(buf.len() as u64, after);
        buf.extend_from_slice(lines);
        let end = buf.len() as u64;
        Box::pin(async move { Ok(end) })
    }
}

#[derive(Default)]
struct MemStores(Arc<Mutex<HashMap<SessionKey, MemStore>>>);

impl MemStores {
    fn get(&self, key: &SessionKey) -> MemStore {
        self.0
            .lock()
            .unwrap()
            .entry(key.clone())
            .or_default()
            .clone()
    }
    fn factory(
        &self,
    ) -> impl Fn(&SessionKey) -> Result<MemStore, StoreError> + Send + Sync + 'static {
        let map = self.0.clone();
        move |key| Ok(map.lock().unwrap().entry(key.clone()).or_default().clone())
    }
}

#[derive(Default)]
struct MemSeat {
    fallen: Mutex<HashSet<String>>,
}

impl Commit for MemSeat {
    fn claim<'a>(
        &'a self,
        _: psyche_outlets::commit::Step,
        _: psyche_types::At,
        _: u64,
        _: u8,
    ) -> BoxFuture<'a, Result<Claimed, Unsure>> {
        Box::pin(async { Err(Unsure("unused".into())) })
    }
    fn release<'a>(&'a self, _: Claim) -> BoxFuture<'a, Result<(), Unsure>> {
        Box::pin(async { Ok(()) })
    }
    fn commit<'a>(
        &'a self,
        _: Claim,
        _: Vec<psyche_outlets::commit::Proposal>,
    ) -> BoxFuture<'a, Result<psyche_outlets::commit::Committed, Unsure>> {
        Box::pin(async { Err(Unsure("unused".into())) })
    }
    fn read<'a>(
        &'a self,
        _: &'a str,
        _: &'a Owner,
        _: u64,
        _: usize,
    ) -> BoxFuture<'a, Result<Vec<psyche_outlets::commit::Record>, Unsure>> {
        Box::pin(async { Ok(vec![]) })
    }
    fn done<'a>(
        &'a self,
        _: &'a str,
        _: &'a Owner,
        _: u64,
        _: usize,
    ) -> BoxFuture<'a, Result<Vec<(u64, psyche_outlets::commit::StepKey)>, Unsure>> {
        Box::pin(async { Ok(vec![]) })
    }
    fn fallen<'a>(
        &'a self,
        sources: &'a [SourceRef],
    ) -> BoxFuture<'a, Result<Vec<SourceRef>, Unsure>> {
        let fallen = self.fallen.lock().unwrap();
        let out = sources
            .iter()
            .filter(|s| fallen.contains(&s.id))
            .cloned()
            .collect();
        Box::pin(async move { Ok(out) })
    }
    fn fallen_since<'a>(
        &'a self,
        _: u64,
        _: usize,
    ) -> BoxFuture<'a, Result<Vec<(u64, SourceRef)>, Unsure>> {
        Box::pin(async { Ok(vec![]) })
    }
    fn stop<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<u64, Unsure>> {
        Box::pin(async { Ok(1) })
    }
    fn start<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<u64, Unsure>> {
        Box::pin(async { Ok(1) })
    }
}

impl SessionSeat for MemSeat {
    fn withdraw_source<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<(), Unsure>> {
        self.fallen.lock().unwrap().insert(id.into());
        Box::pin(async { Ok(()) })
    }
}

struct AllowAll;
impl Rules for AllowAll {
    fn may(&self, _: &SessionKey, _: &Call, _: bool) -> Option<bool> {
        Some(true)
    }
}

struct AskDanger;
impl Rules for AskDanger {
    fn may(&self, _: &SessionKey, call: &Call, yes: bool) -> Option<bool> {
        (call.tool != "danger" || yes).then_some(true)
    }
}

fn classify(name: &str) -> Kind {
    match name {
        "danger" => Kind::Outward,
        "delegate" => Kind::Child,
        _ => Kind::Read,
    }
}

fn key(name: &str) -> SessionKey {
    SessionKey {
        owner: Owner::new("equiv", "person", "agent").unwrap(),
        name: name.into(),
    }
}

fn tool_def(name: &str) -> Tool {
    Tool {
        name: name.into(),
        about: name.into(),
        schema: Json(r#"{"type":"object","properties":{}}"#.into()),
    }
}

fn opening(k: &SessionKey, folder: &str, tools: Vec<Tool>) -> Opening {
    let names = tools.iter().map(|t| t.name.clone()).collect();
    Opening {
        affinity: k.clone(),
        format: Format::Messages,
        model: "script".into(),
        effort: "low".into(),
        thinking: None,
        max_output: 64,
        lane: Lane("test".into()),
        fixed: "Test.".into(),
        tail: String::new(),
        tools,
        shape: None,
        grant: ChildGrant {
            folder: folder.into(),
            tools: names,
            limits: Limits {
                turns: 20,
                retries: 1,
                deaths: 3,
                all_deaths: 10,
                ms: 30_000,
            },
        },
        parent: None,
    }
}

struct Pieces(std::vec::IntoIter<Piece>);
impl Answering for Pieces {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async { self.0.next().map(Ok) })
    }
}

type PlanFn = Box<dyn Fn(usize, &Wire) -> Vec<Piece> + Send + Sync>;

struct Script {
    sent: AtomicUsize,
    plan: PlanFn,
}

impl Script {
    fn new(f: impl Fn(usize, &Wire) -> Vec<Piece> + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self {
            sent: 0.into(),
            plan: Box::new(f),
        })
    }
}

impl Model for Script {
    fn wire(&self, r: &Request) -> Result<Wire, ModelError> {
        psyche_model::wire::wire(r, Format::Messages, "equiv")
    }
    fn send<'a>(
        &'a self,
        w: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        let n = self.sent.fetch_add(1, SeqCst);
        let pieces = (self.plan)(n, w);
        Box::pin(async move { Ok(Box::new(Pieces(pieces.into_iter())) as Box<dyn Answering + 'a>) })
    }
}

fn call_piece(id: &str, tool: &str, args: &str) -> Piece {
    Piece::Block(Block::Call {
        item_id: None,
        id: id.into(),
        tool: tool.into(),
        args: Json(args.into()),
    })
}

fn done_pieces(text: &str) -> Vec<Piece> {
    vec![
        Piece::Text(text.into()),
        Piece::Block(Block::Text(text.into())),
        Piece::End(Stop::Done),
    ]
}

struct GatedTools {
    next: AtomicU64,
    gate_tool: Option<&'static str>,
    started: Arc<Notify>,
    release: Arc<Notify>,
}

impl GatedTools {
    fn fast() -> Arc<Self> {
        Arc::new(Self {
            next: 1.into(),
            gate_tool: None,
            started: Arc::new(Notify::new()),
            release: Arc::new(Notify::new()),
        })
    }
    fn gated(name: &'static str) -> Arc<Self> {
        Arc::new(Self {
            next: 1.into(),
            gate_tool: Some(name),
            started: Arc::new(Notify::new()),
            release: Arc::new(Notify::new()),
        })
    }
}

struct ToolRun {
    id: Identity,
    gated: bool,
    started: Arc<Notify>,
    release: Arc<Notify>,
    output: String,
}

impl Pending for ToolRun {
    fn identity(&self) -> Identity {
        self.id.clone()
    }
    fn release(self: Box<Self>, _: Release<'_>) -> Option<Box<dyn Running>> {
        Some(self)
    }
}

impl Running for ToolRun {
    fn finish(&mut self) -> BoxFuture<'_, ActResult> {
        let gated = self.gated;
        let started = self.started.clone();
        let release = self.release.clone();
        let output = self.output.clone();
        Box::pin(async move {
            if gated {
                started.notify_waiters();
                release.notified().await;
            }
            ActResult::Completed(output)
        })
    }
    fn stop(self: Box<Self>) -> BoxFuture<'static, psyche_record::tools::Stopped> {
        Box::pin(async {
            psyche_record::tools::Stopped {
                gone: true,
                text: String::new(),
            }
        })
    }
}

impl Tools for GatedTools {
    fn launch(&self, begun: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>> {
        let n = self.next.fetch_add(1, SeqCst);
        let mut launch_id = [0; 16];
        launch_id[..8].copy_from_slice(&n.to_le_bytes());
        let tool = begun.call().tool.clone();
        let gated = self.gate_tool == Some(tool.as_str());
        let started = self.started.clone();
        let release = self.release.clone();
        Box::pin(async move {
            Ok(Box::new(ToolRun {
                id: Identity {
                    pid: 1,
                    start_time: n,
                    launch_id,
                },
                gated,
                started,
                release,
                output: format!("ok:{tool}"),
            }) as Box<dyn Pending>)
        })
    }
    fn reopen<'a>(&'a self, _: &'a Identity) -> BoxFuture<'a, Reopened> {
        Box::pin(async { Reopened::Gone })
    }
    fn check<'a>(&'a self, _: Gone<'a>) -> BoxFuture<'a, Effect> {
        Box::pin(async { Effect::Unknown })
    }
}

async fn wait_ended(events: &mut crate::live::Events) -> Event {
    timeout(Duration::from_secs(10), async {
        loop {
            match events.recv().await.expect("stream closed early") {
                ev if matches!(ev.kind, EventKind::Ended { .. }) => return ev,
                ev => {
                    if let EventKind::Failure(msg) = &ev.kind {
                        panic!("unexpected failure: {msg}");
                    }
                }
            }
        }
    })
    .await
    .expect("timed out waiting for Ended")
}

async fn wait_question(events: &mut crate::live::Events) -> (QuestionId, String) {
    timeout(Duration::from_secs(10), async {
        loop {
            match events.recv().await.expect("stream closed early") {
                Event {
                    kind: EventKind::Question { id, call_id, .. },
                    ..
                } => return (id, call_id),
                ev => {
                    if let EventKind::Failure(msg) = &ev.kind {
                        panic!("unexpected failure: {msg}");
                    }
                }
            }
        }
    })
    .await
    .expect("timed out waiting for Question")
}

fn persisted_events(feed: &Feed) -> Vec<Event> {
    feed.entries
        .lock()
        .unwrap()
        .iter()
        .filter(|e| e.seq.is_some())
        .cloned()
        .collect()
}

async fn load_session(k: &SessionKey, store: MemStore) -> (Vec<Item>, Vec<Json>) {
    let s = Session::open(k.clone(), RunId(1), &Gate::new(Box::new(AllowAll)), store)
        .await
        .unwrap();
    (s.items().unwrap().to_vec(), s.read().to_vec())
}

async fn assert_matches_full_project(
    live: &Live,
    k: &SessionKey,
    store: MemStore,
) -> (Vec<Item>, Vec<Event>) {
    let actual = persisted_events(&live.feed);
    let (items, lines) = load_session(k, store).await;
    let expected = super::project(&items, &lines);
    assert_eq!(
        actual, expected,
        "incremental publish diverged from full project"
    );
    (items, actual)
}

fn make_app(
    model: Arc<dyn Model>,
    rules: Box<dyn Rules>,
    tools: Option<Arc<dyn Tools>>,
    seat: Option<Arc<dyn SessionSeat>>,
    stores: &MemStores,
) -> Icarus {
    let mut parts = Parts::new(model, Gate::new(rules), stores.factory());
    parts.hands = tools;
    parts.seat = seat;
    parts.classify = classify;
    parts.child_tools = |_| true;
    Icarus::new(parts)
}

#[tokio::test]
async fn publish_matches_project_new_run_after_ended() {
    let stores = MemStores::default();
    let k = key("new_run");
    let model = Script::new(|turn, _| match turn {
        0 => vec![call_piece("c1", "read", "{}"), Piece::End(Stop::Calls)],
        1 => done_pieces("r1"),
        2 => vec![call_piece("c2", "read", "{}"), Piece::End(Stop::Calls)],
        _ => done_pieces("r2"),
    });
    let app = make_app(
        model,
        Box::new(AllowAll),
        Some(GatedTools::fast()),
        None,
        &stores,
    );
    let live = app
        .open(
            k.clone(),
            opening(&k, "/tmp/equiv", vec![tool_def("read")]),
            How::Create,
            Some(("first".into(), Delivery::Immediate)),
        )
        .await
        .unwrap();
    let mut ev = live.events();
    let end1 = wait_ended(&mut ev).await;
    assert_eq!(end1.run, RunId(1));

    live.say("second", Delivery::Immediate).await.unwrap();
    let end2 = wait_ended(&mut ev).await;
    assert_eq!(end2.run, RunId(2));

    live.close().await.unwrap();
    assert_matches_full_project(&live, &k, stores.get(&k)).await;
}

#[tokio::test]
async fn publish_matches_project_reopened_session() {
    let stores = MemStores::default();
    let k = key("reopen");
    let op = opening(&k, "/tmp/equiv", vec![tool_def("read")]);
    {
        let model = Script::new(|turn, _| match turn {
            0 => vec![call_piece("c1", "read", "{}"), Piece::End(Stop::Calls)],
            _ => done_pieces("r1"),
        });
        let app = make_app(
            model,
            Box::new(AllowAll),
            Some(GatedTools::fast()),
            None,
            &stores,
        );
        let live = app
            .open(
                k.clone(),
                op.clone(),
                How::Create,
                Some(("one".into(), Delivery::Immediate)),
            )
            .await
            .unwrap();
        let mut ev = live.events();
        assert_eq!(wait_ended(&mut ev).await.run, RunId(1));
        live.close().await.unwrap();
        assert_matches_full_project(&live, &k, stores.get(&k)).await;
    }
    let model = Script::new(|turn, _| match turn {
        0 => vec![call_piece("c2", "read", "{}"), Piece::End(Stop::Calls)],
        _ => done_pieces("r2"),
    });
    let app = make_app(
        model,
        Box::new(AllowAll),
        Some(GatedTools::fast()),
        None,
        &stores,
    );
    let live = app.open(k.clone(), op, How::Resume, None).await.unwrap();
    let mut ev = live.events();
    live.say("two", Delivery::Immediate).await.unwrap();
    assert_eq!(wait_ended(&mut ev).await.run, RunId(2));
    live.close().await.unwrap();
    assert_matches_full_project(&live, &k, stores.get(&k)).await;
}

#[tokio::test]
async fn publish_matches_project_withdrawal() {
    let stores = MemStores::default();
    let seat = Arc::new(MemSeat::default());
    let k = key("withdrawal");
    let tools = GatedTools::gated("slow");
    let model = Script::new(|turn, _| match turn {
        0 => vec![call_piece("c1", "slow", "{}"), Piece::End(Stop::Calls)],
        1 => done_pieces("r1"),
        _ => done_pieces("r2"),
    });
    let app = make_app(
        model,
        Box::new(AllowAll),
        Some(tools.clone()),
        Some(seat.clone()),
        &stores,
    );
    let live = app
        .open(
            k.clone(),
            opening(&k, "/tmp/equiv", vec![tool_def("slow")]),
            How::Create,
            Some(("start".into(), Delivery::Immediate)),
        )
        .await
        .unwrap();
    let mut ev = live.events();

    timeout(Duration::from_secs(10), tools.started.notified())
        .await
        .unwrap();
    // Queue two follow-up messages while the tool is running; then take back the second
    // after Entry::Words has been recorded and published, and stop so `kept` stays Unread at Ended.
    let kept = live.say("keep me", Delivery::FollowUp).await.unwrap();
    let dropped = live.say("drop me", Delivery::FollowUp).await.unwrap();
    assert_eq!(live.take_back(dropped).await.unwrap(), Status::Taken);
    assert_eq!(live.stop().await.unwrap(), Stopped::Stopped);

    assert_eq!(wait_ended(&mut ev).await.run, RunId(1));

    // Also withdraw a source and run a second turn so Entry::Withdrawn is covered.
    live.forget(SourceRef {
        id: "external-note".into(),
        revision: 1,
    })
    .await
    .unwrap();
    live.say("after forget", Delivery::Immediate).await.unwrap();
    assert_eq!(wait_ended(&mut ev).await.run, RunId(2));

    live.close().await.unwrap();
    let (items, actual) = assert_matches_full_project(&live, &k, stores.get(&k)).await;
    assert!(
        actual
            .iter()
            .any(|e| matches!(e.kind, EventKind::Unread { id, .. } if id == kept)),
        "expected kept message to be emitted as Unread"
    );
    assert!(
        !actual
            .iter()
            .any(|e| matches!(e.kind, EventKind::Unread { id, .. } if id == dropped)),
        "taken-back message must not be emitted as Unread"
    );
    assert!(
        items.iter().any(
            |i| matches!(&i.event, Entry::Withdrawn { source } if source.id == "external-note")
        ),
        "expected Entry::Withdrawn in journal"
    );
}

#[tokio::test]
async fn publish_matches_project_shortened_conversation() {
    let stores = MemStores::default();
    let k = key("shorten");
    let model = Script::new(|turn, _| match turn {
        0 => vec![call_piece("c1", "read", "{}"), Piece::End(Stop::Calls)],
        1 => done_pieces("r1"),
        _ => done_pieces("r2"),
    });
    let app = make_app(
        model,
        Box::new(AllowAll),
        Some(GatedTools::fast()),
        None,
        &stores,
    );
    let live = app
        .open(
            k.clone(),
            opening(&k, "/tmp/equiv", vec![tool_def("read")]),
            How::Create,
            Some(("start".into(), Delivery::Immediate)),
        )
        .await
        .unwrap();
    let mut ev = live.events();
    assert_eq!(wait_ended(&mut ev).await.run, RunId(1));

    live.shorten("too long".into()).await.unwrap();
    live.say("continue", Delivery::Immediate).await.unwrap();
    assert_eq!(wait_ended(&mut ev).await.run, RunId(2));

    live.close().await.unwrap();
    let (_, actual) = assert_matches_full_project(&live, &k, stores.get(&k)).await;
    assert!(
        actual
            .iter()
            .any(|e| matches!(&e.kind, EventKind::Shortened { reason } if reason == "requested")),
        "expected Shortened event"
    );
}

#[tokio::test]
async fn publish_matches_project_late_tool_result() {
    let stores = MemStores::default();
    let k = key("late_tool");
    let model = Script::new(|turn, _| match turn {
        0 => vec![
            call_piece("c_out", "danger", "{}"),
            call_piece("c_read", "read", "{}"),
            Piece::End(Stop::Calls),
        ],
        _ => done_pieces("done"),
    });
    let app = make_app(
        model,
        Box::new(AskDanger),
        Some(GatedTools::fast()),
        None,
        &stores,
    );
    let live = app
        .open(
            k.clone(),
            opening(&k, "/tmp/equiv", vec![tool_def("danger"), tool_def("read")]),
            How::Create,
            Some(("go".into(), Delivery::Immediate)),
        )
        .await
        .unwrap();
    let mut ev = live.events();
    let (qid, call_id) = wait_question(&mut ev).await;
    assert_eq!(call_id, "c_out");

    // Wait for the read tool to complete while c_out waits on permission,
    // forcing Entry::Pending for c_out and Entry::LateTool once approved.
    timeout(Duration::from_secs(10), async {
        loop {
            match ev.recv().await.unwrap().kind {
                EventKind::ToolEnded { call_id, .. } if call_id == "c_read" => break,
                EventKind::Failure(msg) => panic!("failure: {msg}"),
                _ => {}
            }
        }
    })
    .await
    .unwrap();

    assert_eq!(
        live.answer(qid, Decision::Yes).await.unwrap(),
        Status::Taken
    );
    assert_eq!(wait_ended(&mut ev).await.run, RunId(1));

    live.close().await.unwrap();
    let (items, actual) = assert_matches_full_project(&live, &k, stores.get(&k)).await;
    assert!(
        items
            .iter()
            .any(|i| matches!(&i.event, Entry::LateTool { id, .. } if id == "c_out")),
        "expected Entry::LateTool for c_out"
    );
    assert!(
        actual
            .iter()
            .any(|e| matches!(e.kind, EventKind::Question { .. }))
    );
    assert!(
        actual
            .iter()
            .any(|e| matches!(e.kind, EventKind::QuestionClosed { yes: true, .. }))
    );
    assert!(
        actual.iter().any(
            |e| matches!(&e.kind, EventKind::ToolOutput { call_id, .. } if call_id == "c_out")
        )
    );
    assert!(
        actual
            .iter()
            .any(|e| matches!(&e.kind, EventKind::ToolEnded { call_id, .. } if call_id == "c_out"))
    );
}

#[tokio::test]
async fn publish_matches_project_child() {
    let stores = MemStores::default();
    let k = key("parent");
    let root = std::env::temp_dir().join(format!("psyche-equiv-child-{}", std::process::id()));
    let east = root.join("east");
    std::fs::create_dir_all(&east).unwrap();
    let folder = root.canonicalize().unwrap().to_str().unwrap().to_string();

    let model = Script::new(|_, w| {
        let body = std::str::from_utf8(&w.bytes).unwrap();
        if body.contains("\"inspect\"") && !body.contains("\"review\"") {
            done_pieces("bridge open")
        } else if body.contains("bridge open") {
            done_pieces("finished")
        } else {
            vec![
                call_piece(
                    "survey",
                    "delegate",
                    r#"{"name":"east","task":"inspect","folder":"east","tools":[]}"#,
                ),
                Piece::End(Stop::Calls),
            ]
        }
    });
    let app = make_app(model, Box::new(AllowAll), None, None, &stores);
    let live = app
        .open(
            k.clone(),
            opening(&k, &folder, vec![crate::live::delegate_tool()]),
            How::Create,
            Some(("review".into(), Delivery::Immediate)),
        )
        .await
        .unwrap();
    let mut ev = live.events();
    let end = wait_ended(&mut ev).await;
    assert_eq!(end.run, RunId(1));
    live.close().await.unwrap();
    let _ = std::fs::remove_dir_all(&root);

    let (items, _) = assert_matches_full_project(&live, &k, stores.get(&k)).await;
    assert!(
        items
            .iter()
            .any(|i| matches!(i.event, Entry::ChildSettled(_))),
        "expected Entry::ChildSettled in parent journal"
    );
}

#[tokio::test]
async fn publish_matches_project_stop() {
    let stores = MemStores::default();
    let k = key("stop");
    let tools = GatedTools::gated("slow");
    let model = Script::new(|turn, _| match turn {
        0 => vec![call_piece("c1", "slow", "{}"), Piece::End(Stop::Calls)],
        _ => done_pieces("unreachable"),
    });
    let app = make_app(
        model,
        Box::new(AllowAll),
        Some(tools.clone()),
        None,
        &stores,
    );
    let live = app
        .open(
            k.clone(),
            opening(&k, "/tmp/equiv", vec![tool_def("slow")]),
            How::Create,
            Some(("run".into(), Delivery::Immediate)),
        )
        .await
        .unwrap();
    let mut ev = live.events();
    timeout(Duration::from_secs(10), tools.started.notified())
        .await
        .unwrap();

    assert_eq!(live.stop().await.unwrap(), Stopped::Stopped);
    let end = wait_ended(&mut ev).await;
    assert!(
        matches!(&end.kind, EventKind::Ended { why, answer: None } if why == "Stopped"),
        "expected Ended(Stopped), got {:?}",
        end.kind
    );
    live.close().await.unwrap();
    assert_matches_full_project(&live, &k, stores.get(&k)).await;
}

#[tokio::test]
async fn publish_matches_project_opening_publishes_history_once() {
    // Part A: reopen completed session — history published once, then new run appends cleanly.
    {
        let stores = MemStores::default();
        let k = key("open_once_ended");
        let op = opening(&k, "/tmp/equiv", vec![tool_def("read")]);
        {
            let model = Script::new(|turn, _| match turn {
                0 => vec![call_piece("c1", "read", "{}"), Piece::End(Stop::Calls)],
                _ => done_pieces("r1"),
            });
            let app = make_app(
                model,
                Box::new(AllowAll),
                Some(GatedTools::fast()),
                None,
                &stores,
            );
            let live = app
                .open(
                    k.clone(),
                    op.clone(),
                    How::Create,
                    Some(("one".into(), Delivery::Immediate)),
                )
                .await
                .unwrap();
            let mut ev = live.events();
            assert_eq!(wait_ended(&mut ev).await.run, RunId(1));
            live.close().await.unwrap();
        }
        let model = Script::new(|turn, _| match turn {
            0 => vec![call_piece("c2", "read", "{}"), Piece::End(Stop::Calls)],
            _ => done_pieces("r2"),
        });
        let app = make_app(
            model,
            Box::new(AllowAll),
            Some(GatedTools::fast()),
            None,
            &stores,
        );
        let live = app.open(k.clone(), op, How::Resume, None).await.unwrap();
        let (_, at_open) = assert_matches_full_project(&live, &k, stores.get(&k)).await;
        assert_eq!(live.start, at_open.len());

        let mut ev = live.events();
        live.say("two", Delivery::Immediate).await.unwrap();
        assert_eq!(wait_ended(&mut ev).await.run, RunId(2));
        live.close().await.unwrap();
        assert_matches_full_project(&live, &k, stores.get(&k)).await;
    }

    // Part B: reopen session with an unclosed permission Question.
    {
        let stores = MemStores::default();
        let k = key("open_once_question");
        let op = opening(&k, "/tmp/equiv", vec![tool_def("danger")]);
        let q_seq = {
            let model = Script::new(|turn, _| match turn {
                0 => vec![call_piece("c_out", "danger", "{}"), Piece::End(Stop::Calls)],
                _ => done_pieces("after"),
            });
            let app = make_app(
                model,
                Box::new(AskDanger),
                Some(GatedTools::fast()),
                None,
                &stores,
            );
            let live = app
                .open(
                    k.clone(),
                    op.clone(),
                    How::Create,
                    Some(("ask".into(), Delivery::Immediate)),
                )
                .await
                .unwrap();
            let mut ev = live.events();
            wait_question(&mut ev).await;
            live.close().await.unwrap();
            let (items, _) = load_session(&k, stores.get(&k)).await;
            items
                .iter()
                .find(|i| matches!(i.event, Entry::Question { .. }))
                .unwrap()
                .seq
        };

        let model = Script::new(|_, _| done_pieces("after"));
        let app = make_app(
            model,
            Box::new(AskDanger),
            Some(GatedTools::fast()),
            None,
            &stores,
        );
        let live = app.open(k.clone(), op, How::Resume, None).await.unwrap();
        let (items_at_open, lines_at_open) = load_session(&k, stores.get(&k)).await;
        let expected_at_open = super::project(&items_at_open, &lines_at_open);
        let feed_at_open = persisted_events(&live.feed);
        assert_eq!(live.start, expected_at_open.len());
        assert_eq!(&feed_at_open[..live.start], expected_at_open.as_slice());
        assert_eq!(feed_at_open.len(), live.start + 1);
        assert_eq!(feed_at_open[live.start].seq, Some(q_seq));
        assert!(matches!(
            feed_at_open[live.start].kind,
            EventKind::Question { .. }
        ));

        let qid = match &feed_at_open[live.start].kind {
            EventKind::Question { id, .. } => *id,
            other => panic!("expected Question reminder, got {other:?}"),
        };
        let mut ev = live.events();
        assert_eq!(
            live.answer(qid, Decision::Yes).await.unwrap(),
            Status::Taken
        );
        assert_eq!(wait_ended(&mut ev).await.run, RunId(1));
        live.close().await.unwrap();

        let (final_items, final_lines) = load_session(&k, stores.get(&k)).await;
        let final_expected = super::project(&final_items, &final_lines);
        let mut final_actual = persisted_events(&live.feed);
        let reminder = final_actual.remove(live.start);
        assert_eq!(reminder.seq, Some(q_seq));
        assert_eq!(final_actual, final_expected);
    }
}
