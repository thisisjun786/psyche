// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::live::{Decision, Feed, How, Icarus, Live, Parts, SessionSeat, Status, Stopped};
use psys_outlets::{
    BoxFuture, Store,
    commit::{Claim, Claimed, Commit, RecordReader},
    model::{Answering, Model},
    store::{Opened, StoreError, Writer},
};
use psys_permission::{Gate, Rules};
use psys_session_journal::{Begun, Session, tools::*};
use psys_types::{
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

#[derive(Debug, Clone, Default)]
pub(in crate::live) struct MemStore {
    lines: Arc<Mutex<Vec<Json>>>,
}

impl psys_outlets::store::Purge for MemStore {
    fn purge<'a>(
        &'a self,
        _: &'a Writer,
        after: u64,
        fallen: &'a [SourceRef],
        _: psys_types::At,
    ) -> BoxFuture<'a, Result<Vec<Json>, StoreError>> {
        Box::pin(async move {
            // The projection test withdraws a source nobody ever consumed.
            let lines = self.lines.lock().unwrap();
            assert_eq!(lines.len() as u64, after);
            assert!(fallen.iter().all(|s| s.id == "external-note"));
            assert_eq!(
                lines
                    .iter()
                    .filter(|l| l.0.contains("external-note"))
                    .count(),
                1
            );
            Ok(lines.clone())
        })
    }
}

impl Store for MemStore {
    fn open<'a>(&'a self, k: SessionKey) -> BoxFuture<'a, Result<Opened, StoreError>> {
        let lines = self.lines.lock().unwrap().clone();
        Box::pin(async move {
            Ok(Opened {
                writer: Writer::issue(k, 1).with_purge(Arc::new(self.clone())),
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
pub(in crate::live) struct MemSeat {
    fallen: Mutex<HashSet<String>>,
}

impl RecordReader for MemSeat {
    fn read<'a>(
        &'a self,
        _: &'a str,
        _: &'a Owner,
        _: u64,
        _: usize,
    ) -> BoxFuture<'a, Result<Vec<psys_outlets::commit::Record>, Unsure>> {
        Box::pin(async { Ok(vec![]) })
    }
    fn done<'a>(
        &'a self,
        _: &'a str,
        _: &'a Owner,
        _: u64,
        _: usize,
    ) -> BoxFuture<'a, Result<Vec<(u64, psys_outlets::commit::StepKey)>, Unsure>> {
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
}

impl Commit for MemSeat {
    fn claim<'a>(
        &'a self,
        _: psys_outlets::commit::Step,
        _: psys_types::At,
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
        _: Vec<psys_outlets::commit::Proposal>,
    ) -> BoxFuture<'a, Result<psys_outlets::commit::Committed, Unsure>> {
        Box::pin(async { Err(Unsure("unused".into())) })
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

pub(in crate::live) fn key(name: &str) -> SessionKey {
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

pub(in crate::live) fn opening(k: &SessionKey, folder: &str, tools: Vec<Tool>) -> Opening {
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
        psys_outlets::wire::wire(r, Format::Messages, "equiv")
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
}

impl GatedTools {
    fn launches(&self) -> u64 {
        self.next.load(SeqCst) - 1
    }

    fn fast() -> Arc<Self> {
        Arc::new(Self {
            next: 1.into(),
            gate_tool: None,
            started: Arc::new(Notify::new()),
        })
    }
    fn gated(name: &'static str) -> Arc<Self> {
        Arc::new(Self {
            next: 1.into(),
            gate_tool: Some(name),
            started: Arc::new(Notify::new()),
        })
    }
}

struct ToolRun {
    id: Identity,
    gated: bool,
    started: Arc<Notify>,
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
        let output = self.output.clone();
        Box::pin(async move {
            if gated {
                started.notify_one();
                std::future::pending::<()>().await;
            }
            ActResult::Completed(output)
        })
    }
    fn stop(self: Box<Self>) -> BoxFuture<'static, psys_session_journal::tools::Stopped> {
        Box::pin(async {
            psys_session_journal::tools::Stopped {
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
        Box::pin(async move {
            Ok(Box::new(ToolRun {
                id: Identity {
                    pid: 1,
                    start_time: n,
                    launch_id,
                },
                gated,
                started,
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
    let log = feed.log.lock().unwrap();
    log.kept
        .iter()
        .filter(|(_, e)| e.seq.is_some())
        .map(|(_, e)| e.clone())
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
async fn no_turn_budget_blocks_model_and_tool_start() {
    let stores = MemStores::default();
    let key = key("no_budget");
    let tools = GatedTools::fast();
    let model =
        Script::new(|_, _| vec![call_piece("first", "danger", "{}"), Piece::End(Stop::Calls)]);
    let app = make_app(
        model.clone(),
        Box::new(AllowAll),
        Some(tools.clone()),
        None,
        &stores,
    );
    let mut settings = opening(&key, "/tmp/equiv", vec![tool_def("danger")]);
    settings.grant.limits.turns = 0;
    let live = app
        .open(
            key,
            settings,
            How::Create,
            Some(("go".into(), Delivery::Immediate)),
        )
        .await
        .unwrap();
    let end = wait_ended(&mut live.events()).await;
    assert!(matches!(end.kind, EventKind::Ended { why, .. } if why == "Limit"));
    live.close().await.unwrap();
    assert_eq!(model.sent.load(SeqCst), 0);
    assert_eq!(tools.launches(), 0);
}

#[tokio::test]
async fn a_complete_outward_call_in_a_cut_off_answer_never_launches() {
    let stores = MemStores::default();
    let k = key("cut_off");
    let tools = GatedTools::fast();
    let model = Script::new(|_, _| {
        vec![
            call_piece("first", "danger", "{}"),
            Piece::Text("unfinished".into()),
            Piece::End(Stop::CutOff),
        ]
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
            opening(&k, "/tmp/equiv", vec![tool_def("danger")]),
            How::Create,
            Some(("go".into(), Delivery::Immediate)),
        )
        .await
        .unwrap();
    let end = wait_ended(&mut live.events()).await;
    assert!(matches!(end.kind, EventKind::Ended { why, .. } if why == "CutOff"));
    live.close().await.unwrap();
    assert_eq!(tools.launches(), 0);
    let (items, _) = load_session(&k, stores.get(&k)).await;
    assert!(
        !items
            .iter()
            .any(|i| matches!(i.event, Entry::Question { .. }))
    );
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
            opening(&k, &folder, vec![crate::delegate_tool()]),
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
        let tools = GatedTools::fast();
        let q_seq = {
            let model = Script::new(|turn, _| match turn {
                0 => vec![call_piece("c_out", "danger", "{}"), Piece::End(Stop::Calls)],
                _ => done_pieces("after"),
            });
            let app = make_app(
                model,
                Box::new(AskDanger),
                Some(tools.clone()),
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
            let other = key("independent");
            let second = app
                .open(
                    other.clone(),
                    opening(&other, "/tmp/equiv", vec![]),
                    How::Create,
                    Some(("another question".into(), Delivery::Immediate)),
                )
                .await
                .unwrap();
            let end = wait_ended(&mut second.events()).await;
            assert!(matches!(end.kind, EventKind::Ended { answer: Some(a), .. } if a == "after"));
            second.close().await.unwrap();
            assert_eq!(tools.launches(), 0);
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
            Some(tools.clone()),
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
        assert_eq!(live.answer(qid, Decision::Yes).await.unwrap(), Status::Late);
        assert_eq!(wait_ended(&mut ev).await.run, RunId(1));
        assert_eq!(tools.launches(), 1);
        live.close().await.unwrap();

        let (final_items, final_lines) = load_session(&k, stores.get(&k)).await;
        let final_expected = super::project(&final_items, &final_lines);
        let mut final_actual = persisted_events(&live.feed);
        let reminder = final_actual.remove(live.start);
        assert_eq!(reminder.seq, Some(q_seq));
        assert_eq!(final_actual, final_expected);
    }
}

fn held_previews(feed: &Feed) -> usize {
    feed.log.lock().unwrap().previews.len()
}

fn live_over(feed: &Feed, opened: u64, start: usize) -> Live {
    Live {
        health: crate::RunHealth::new([]),
        workers: Arc::default(),
        tx: tokio::sync::mpsc::unbounded_channel().0,
        slots: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
        stop: Default::default(),
        feed: feed.clone(),
        opened,
        start,
        closed: tokio::sync::watch::channel(Some(Ok(()))).1,
    }
}

fn text(run: u64, n: usize) -> Event {
    Event {
        run: RunId(run),
        seq: None,
        kind: EventKind::Text(format!("{run}:{n}")),
    }
}

fn durable(run: u64, seq: u64) -> Event {
    Event {
        run: RunId(run),
        seq: Some(seq),
        kind: EventKind::Shortened {
            reason: seq.to_string(),
        },
    }
}

fn ended(run: u64, seq: u64) -> Event {
    Event {
        run: RunId(run),
        seq: Some(seq),
        kind: EventKind::Ended {
            why: "Answer".into(),
            answer: None,
        },
    }
}

/// The feeds above are closed, so an empty log ends the stream.
async fn drain(events: &mut crate::live::Events) -> Vec<Event> {
    let mut seen = Vec::new();
    while let Some(event) = events.recv().await {
        seen.push(event);
    }
    seen
}

fn only_durable(events: &[Event]) -> Vec<Event> {
    events.iter().filter(|e| e.seq.is_some()).cloned().collect()
}

#[tokio::test]
async fn a_long_session_releases_previews_once_read() {
    let feed = Feed::new();
    let live = live_over(&feed, 0, 0);
    let mut events = live.events();
    let mut pushed = Vec::new();
    let mut seen = Vec::new();
    for run in 1..=40 {
        for n in 0..500 {
            pushed.push(text(run, n));
        }
        pushed.push(durable(run, run * 2));
        pushed.push(ended(run, run * 2 + 1));
        for event in &pushed[pushed.len() - 502..] {
            feed.push(event.clone());
        }
        seen.extend(drain(&mut events).await);
        assert_eq!(held_previews(&feed), 0, "run {run} left read previews");
    }
    assert_eq!(seen, pushed, "a timely reader sees everything in order");
    assert_eq!(persisted_events(&feed), only_durable(&pushed));
    assert_eq!(
        drain(&mut live.events_after(0)).await,
        only_durable(&pushed)
    );
}

#[tokio::test]
async fn unread_previews_are_bounded_without_losing_durable_events() {
    // An idle reader and no reader at all are held to the same limit.
    for idle in [false, true] {
        let feed = Feed::new();
        let live = live_over(&feed, 0, 0);
        let mut reader = idle.then(|| live.events());
        let mut history = Vec::new();
        for n in 0..5000 {
            feed.push(text(1, n));
            if n % 10 == 0 {
                history.push(durable(1, n as u64 + 1));
                feed.push(history.last().unwrap().clone());
            }
            assert!(held_previews(&feed) <= 1024, "held too many at {n}");
        }
        let mut reader = reader.take().unwrap_or_else(|| live.events());
        let seen = drain(&mut reader).await;
        assert_eq!(only_durable(&seen), history);
        let previews: Vec<_> = seen.into_iter().filter(|e| e.seq.is_none()).collect();
        let newest: Vec<_> = (5000 - 1024..5000).map(|n| text(1, n)).collect();
        assert_eq!(previews, newest);
        assert_eq!(held_previews(&feed), 0);
    }
}

#[tokio::test]
async fn a_run_end_without_readers_drops_previews_of_earlier_runs() {
    let feed = Feed::new();
    let live = live_over(&feed, 0, 0);
    for run in 1..=3 {
        for n in 0..5 {
            feed.push(text(run, n));
        }
        feed.push(ended(run, run));
        assert_eq!(held_previews(&feed), 5, "only run {run} may remain");
    }
    // A caller that subscribes just after a quick run still sees its text.
    let mut expected = vec![ended(1, 1), ended(2, 2)];
    expected.extend((0..5).map(|n| text(3, n)));
    expected.push(ended(3, 3));
    assert_eq!(drain(&mut live.events()).await, expected);
}

#[tokio::test]
async fn readers_share_previews_and_a_dropped_reader_releases_them() {
    let feed = Feed::new();
    let live = live_over(&feed, 0, 0);
    let mut fast = live.events();
    let mut slow = live.events();
    let dropped = live.events();
    let mut pushed: Vec<_> = (0..100).map(|n| text(1, n)).collect();
    pushed.insert(50, durable(1, 1));
    pushed.push(ended(1, 2));
    for event in &pushed {
        feed.push(event.clone());
    }
    assert_eq!(drain(&mut fast).await, pushed);
    for event in &pushed[..60] {
        assert_eq!(slow.recv().await.as_ref(), Some(event));
    }
    assert_eq!(held_previews(&feed), 100, "one reader has read nothing");
    drop(dropped);
    assert_eq!(held_previews(&feed), 41, "only the slow reader remains");
    assert_eq!(drain(&mut slow).await, pushed[60..]);
    assert_eq!(held_previews(&feed), 0);

    // Reconnecting picks up what arrived after the last reader left.
    drop((fast, slow));
    feed.push(text(2, 0));
    feed.push(durable(2, 3));
    assert_eq!(
        drain(&mut live.events_after(2)).await,
        [text(2, 0), durable(2, 3)]
    );
}

#[tokio::test]
async fn reconnecting_after_pruning_repeats_and_skips_nothing() {
    let feed = Feed::new();
    let history: Vec<_> = (1..=20).map(|seq| durable(1, seq)).collect();
    for event in &history {
        feed.push(event.clone());
    }
    // Opening repeats two outstanding questions after the history.
    for reminder in [&history[4], &history[11]] {
        feed.push(reminder.clone());
    }
    let live = live_over(&feed, 20, 20);
    let mut reader = live.events();
    let mut whole = history.clone();
    for seq in 21..=60 {
        for n in 0..100 {
            feed.push(text(2, n));
        }
        whole.push(durable(2, seq));
        feed.push(whole.last().unwrap().clone());
        if seq % 2 == 0 {
            drain(&mut reader).await;
        }
        // Another reader starts partway through and leaves midstream.
        let mut brief = live.events_after(seq - 1);
        assert!(brief.recv().await.is_some());
    }
    assert_eq!(held_previews(&feed), 0);
    for cursor in 0..=60u64 {
        let mut replay = live.events_after(cursor);
        assert_eq!(drain(&mut replay).await, whole[cursor as usize..]);
    }
    let mut expected = vec![history[4].clone(), history[11].clone()];
    expected.extend_from_slice(&whole[20..]);
    assert_eq!(drain(&mut live.events()).await, expected);
}

#[tokio::test]
async fn a_child_feed_keeps_nothing_and_tells_its_parent_nothing() {
    let parent = Feed::new();
    let feed = parent.child(RunId(1), "call".into(), key("child"));
    for n in 0..5000 {
        feed.push(text(1, n));
    }
    feed.push(ended(1, 1));
    feed.transient(RunId(1), EventKind::Failure("child".into()));
    assert_eq!(held_previews(&feed), 0);
    for feed in [&feed, &parent] {
        assert_eq!(drain(&mut live_over(feed, 0, 0).events()).await, []);
    }
}

#[tokio::test]
async fn a_streaming_session_is_bounded_and_loses_no_previews() {
    const CHUNKS: usize = 3000;
    let stores = MemStores::default();
    let k = key("long_stream");
    let model = Script::new(|_, _| {
        let mut pieces: Vec<_> = (0..CHUNKS).map(|_| Piece::Text("x".into())).collect();
        pieces.push(Piece::End(Stop::Done));
        pieces
    });
    let app = make_app(model, Box::new(AllowAll), None, None, &stores);
    let op = opening(&k, "/tmp/equiv", vec![]);
    let live = app.open(k.clone(), op, How::Create, None).await.unwrap();
    let mut events = live.events();
    for run in 1..=4 {
        live.say("go", Delivery::Immediate).await.unwrap();
        let answer = timeout(Duration::from_secs(10), async {
            let mut preview = String::new();
            loop {
                match events.recv().await.unwrap().kind {
                    EventKind::Text(chunk) => preview.push_str(&chunk),
                    EventKind::Ended { answer, .. } => {
                        assert_eq!(answer.as_ref(), Some(&preview));
                        break preview;
                    }
                    _ => {}
                }
                assert!(held_previews(&live.feed) <= 1024);
            }
        })
        .await
        .unwrap();
        assert_eq!(answer.len(), CHUNKS);
        assert_eq!(held_previews(&live.feed), 0, "run {run}");
    }
    // Nobody reads this run. A later join still gets its durable events.
    drop(events);
    live.say("unwatched", Delivery::Immediate).await.unwrap();
    let mut last = live.events_after(0);
    while wait_ended(&mut last).await.run != RunId(5) {}
    live.close().await.unwrap();
    let (_, whole) = assert_matches_full_project(&live, &k, stores.get(&k)).await;
    assert_eq!(drain(&mut live.events_after(0)).await, whole);
}

#[tokio::test]
async fn text_with_a_journal_sequence_is_never_a_disposable_preview() {
    let feed = Feed::new();
    let mut saved = text(1, 0);
    saved.seq = Some(1);
    feed.push(saved.clone());
    for i in 0..=1024 {
        feed.push(text(1, i));
    }
    let live = live_over(&feed, 0, 0);
    assert_eq!(live.events_after(0).recv().await, Some(saved.clone()));
    assert_eq!(persisted_events(&feed), [saved]);
}

#[tokio::test]
async fn the_last_message_and_its_end_are_known_without_the_journal() {
    let stores = MemStores::default();
    let k = key("arrival");
    let op = opening(&k, "/tmp/equiv", vec![]);
    let text = |live: &Live| match live.arrival().map(|last| last.item.event) {
        Some(Entry::Words(message)) => message.text,
        other => panic!("{other:?}"),
    };
    let note = |text: &str, from| psys_types::Note {
        text: text.into(),
        from,
        seen: psys_types::Seen::ModelOnly,
    };
    let ended = {
        let app = make_app(
            Script::new(|_, _| done_pieces("answer")),
            Box::new(AllowAll),
            None,
            None,
            &stores,
        );
        let first = Some(("one".into(), Delivery::Immediate));
        let live = app.open(k.clone(), op.clone(), How::Create, first).await;
        let live = live.unwrap();
        assert_eq!(text(&live), "one");
        let mut ev = live.events();
        for (run, words) in [(1, "one"), (2, "two"), (3, "three")] {
            if run > 1 {
                let said = live.say(words, Delivery::Immediate).await.unwrap();
                // It is there as soon as the caller knows its number.
                let last = live.arrival().unwrap();
                assert_eq!((last.message, last.item.run), (said, RunId(run)));
                assert_eq!(text(&live), words);
            }
            let end = wait_ended(&mut ev).await;
            assert_eq!(live.arrival().unwrap().ended, end.seq);
        }
        assert_eq!(live.last_note("goal"), None);
        for words in ["old", "new"] {
            let added = live.add_note("goal".into(), note(words, vec![])).await;
            added.unwrap();
            assert_eq!(live.last_note("goal").as_deref(), Some(words));
        }
        // A note that falls with its source is not kept here.
        let source = psys_types::SourceRef {
            id: "record:1".into(),
            revision: 1,
        };
        live.add_note("recall".into(), note("memory", vec![source]))
            .await
            .unwrap();
        assert_eq!(live.last_note("recall"), None);
        live.close().await.unwrap();
        live.arrival().unwrap().ended
    };
    assert!(ended.is_some());
    let app = make_app(
        Script::new(|_, _| done_pieces("answer")),
        Box::new(AllowAll),
        None,
        None,
        &stores,
    );
    let live = app.open(k, op, How::Resume, None).await.unwrap();
    assert_eq!(text(&live), "three");
    assert_eq!(live.arrival().unwrap().ended, ended);
    assert_eq!(live.last_note("goal").as_deref(), Some("new"));
    live.close().await.unwrap();
}

#[test]
fn only_new_lines_are_read_for_the_last_message() {
    let words = |seq, run, text: &str| psys_types::Item {
        seq,
        revision: 1,
        at: psys_types::At(0),
        run: RunId(run),
        event: Entry::Words(psys_types::Message {
            id: psys_types::MessageId(seq),
            delivery: Delivery::Immediate,
            text: text.into(),
            files: vec![],
            speaker: None,
        }),
    };
    let feed = Feed::new();
    let live = live_over(&feed, 0, 0);
    let mut items = vec![words(1, 1, "one"), words(2, 1, "more")];
    feed.follow(&items);
    feed.push(ended(1, 3));
    assert_eq!(live.arrival().unwrap().ended, Some(3));
    // A line that was read already is not read again.
    items[1] = words(2, 9, "changed");
    feed.follow(&items);
    assert_eq!(live.arrival().unwrap().item, words(2, 1, "more"));
    items.push(words(4, 2, "two"));
    feed.follow(&items);
    // The end of the earlier run says nothing about this one.
    feed.push(ended(1, 5));
    let last = live.arrival().unwrap();
    assert_eq!((last.item, last.ended), (words(4, 2, "two"), None));
}
