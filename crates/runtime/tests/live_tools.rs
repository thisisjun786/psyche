// SPDX-License-Identifier: AGPL-3.0-only
#[path = "live_tools/advice.rs"]
mod advice;
#[path = "live_tools/after_reuse.rs"]
mod after_reuse;
#[path = "live_tools/approval.rs"]
mod approval;
mod common;
#[path = "live_tools/compaction.rs"]
mod compaction;
#[path = "live_tools/cuts.rs"]
mod cuts;
#[path = "live_tools/deaths.rs"]
mod deaths;
#[path = "live_tools/deferred.rs"]
mod deferred;
#[path = "live_tools/doubtful.rs"]
mod doubtful;
#[path = "live_tools/guards.rs"]
mod guards;
#[path = "live_tools/immediate.rs"]
mod immediate;
#[path = "live_tools/immediate_crash.rs"]
mod immediate_crash;
#[path = "live_tools/interruptions.rs"]
mod interruptions;
#[path = "live_tools/known_cut.rs"]
mod known_cut;
#[path = "live_tools/masking.rs"]
mod masking;
#[path = "live_tools/no_instructions.rs"]
mod no_instructions;
#[path = "live_tools/notices.rs"]
mod notices;
#[path = "live_tools/open_work.rs"]
mod open_work;
#[path = "live_tools/outline.rs"]
mod outline;
#[path = "live_tools/renew.rs"]
mod renew;
#[path = "live_tools/required.rs"]
mod required;
#[path = "live_tools/storage.rs"]
mod storage;
#[path = "live_tools/survivors.rs"]
mod survivors;

use psys_outlets::{
    BoxFuture, Store,
    model::{Answering, Model},
    store::{Opened, StoreError, Writer},
};
use psys_permission::{Gate, Rules};
use psys_runtime::{Decision, EventKind, Events, How, Icarus, Parts, Reason, Status};
use psys_session_journal::{Begun, FileStore, tools::*};
use psys_types::{How as Outcome, *};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::SeqCst},
    },
};
use tokio::{
    sync::Notify,
    time::{Duration, timeout},
};

const ARGS: &str = r#"{"name":"sample"}"#;
const IDENTITY: Identity = Identity {
    pid: 17,
    start_time: 45,
    launch_id: [3; 16],
};

fn key() -> SessionKey {
    SessionKey {
        owner: Owner::new("app", "reader", "guide").unwrap(),
        name: "chat".into(),
    }
}

fn opening(name: &str) -> Opening {
    Opening {
        affinity: key(),
        format: Format::Messages,
        model: "script".into(),
        effort: "low".into(),
        thinking: None,
        max_output: 64,
        lane: Lane("chat".into()),
        fixed: "Answer briefly.".into(),
        tail: String::new(),
        tools: vec![Tool {
            name: name.into(),
            about: "Handle a sample.".into(),
            schema: Json(
                r#"{"type":"object","properties":{"name":{"type":"string"}},"required":["name"]}"#
                    .into(),
            ),
        }],
        shape: None,
        grant: ChildGrant {
            folder: "/work".into(),
            tools: vec![name.into()],
            limits: Limits {
                turns: 4,
                retries: 1,
                deaths: 2,
                all_deaths: 3,
                ms: 5000,
            },
        },
        parent: None,
    }
}

struct Policy {
    ask: bool,
}

impl Rules for Policy {
    fn may(&self, _: &SessionKey, call: &Call, said_yes: bool) -> Option<bool> {
        if call.tool == "read_denied" {
            return Some(false);
        }
        (!self.ask || call.tool == "read_slow" || said_yes).then_some(true)
    }
}

struct Pieces<const N: usize>(std::array::IntoIter<Piece, N>);

impl<const N: usize> Answering for Pieces<N> {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async { self.0.next().map(Ok) })
    }
}

struct Script {
    tool: &'static str,
    sends: AtomicUsize,
    recovering: bool,
}

impl Script {
    fn new(tool: &'static str, how: How) -> Self {
        Self {
            tool,
            sends: AtomicUsize::new(0),
            recovering: how == How::Resume,
        }
    }
}

impl Model for Script {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        common::render(request)
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async move {
            assert_eq!(common::input(wire), "go");
            let turn = self.sends.fetch_add(1, SeqCst);
            if self.tool == "read_slow" && turn == 0 {
                let read = |id: &str, tool: &str| {
                    Piece::Block(Block::Call {
                        item_id: None,
                        id: id.into(),
                        tool: tool.into(),
                        args: Json(ARGS.into()),
                    })
                };
                let batch = [
                    read("first", "read_slow"),
                    read("middle", "read_denied"),
                    read("last", "read_fast"),
                    Piece::End(Stop::Calls),
                ];
                return Ok(Box::new(Pieces(batch.into_iter())) as Box<dyn Answering>);
            }
            let repeat = self.tool == "notify";
            let pieces = if !self.recovering && (turn == 0 || (repeat && turn == 1)) {
                [
                    Piece::Block(Block::Call {
                        item_id: None,
                        id: if turn == 0 { "call_1" } else { "call_2" }.into(),
                        tool: self.tool.into(),
                        args: Json(ARGS.into()),
                    }),
                    Piece::End(Stop::Calls),
                ]
            } else if self.tool == "read_slow" {
                let body: serde_json::Value = serde_json::from_slice(&wire.bytes).unwrap();
                let slots = body["messages"][2]["content"].as_array().unwrap();
                assert_eq!(slots.len(), 3);
                for (slot, id) in slots.iter().zip(["first", "middle", "last"]) {
                    assert_eq!(slot["type"], "tool_result");
                    assert_eq!(slot["tool_use_id"], id);
                    assert_eq!(slot["is_error"], id == "middle");
                }
                assert_eq!(
                    slots[0]["content"],
                    "<<<TOOL_OUTPUT_DATA_ONLY>>>\nslow data\n<<<END_TOOL_OUTPUT_DATA_ONLY>>>"
                );
                assert_eq!(
                    slots[2]["content"],
                    "<<<TOOL_OUTPUT_DATA_ONLY>>>\nfast data\n<<<END_TOOL_OUTPUT_DATA_ONLY>>>"
                );
                [Piece::Text("batch finished".into()), Piece::End(Stop::Done)]
            } else {
                let body: serde_json::Value = serde_json::from_slice(&wire.bytes).unwrap();
                let result = &body["messages"][if repeat { 4 } else { 2 }]["content"][0];
                assert_eq!(result["type"], "tool_result");
                assert_eq!(
                    result["tool_use_id"],
                    if repeat { "call_2" } else { "call_1" }
                );
                if self.recovering || repeat {
                    assert!(
                        result["content"]
                            .as_str()
                            .unwrap()
                            .to_lowercase()
                            .contains("unknown")
                    );
                } else {
                    assert_eq!(
                        result["content"],
                        "<<<TOOL_OUTPUT_DATA_ONLY>>>\nsample data\n<<<END_TOOL_OUTPUT_DATA_ONLY>>>"
                    );
                    assert_eq!(result["is_error"], false);
                }
                [Piece::Text("finished".into()), Piece::End(Stop::Done)]
            };
            Ok(Box::new(Pieces(pieces.into_iter())) as Box<dyn Answering>)
        })
    }
}

#[derive(Default)]
struct Counts {
    pause_before_start: std::sync::atomic::AtomicBool,
    pause_at_receipt: std::sync::atomic::AtomicBool,
    pause_after: std::sync::Mutex<Option<&'static str>>,
    syncs: AtomicUsize,
    during_launch: std::sync::Mutex<Option<psys_runtime::Live>>,
    launches: AtomicUsize,
    releases: AtomicUsize,
    ledger: std::sync::Mutex<Vec<String>>,
    checks: AtomicUsize,
    checked_effect: Option<Effect>,
    first_started: Notify,
    last_finished: Notify,
}

struct Hands {
    journal: PathBuf,
    counts: Arc<Counts>,
}

struct Waiting {
    journal: PathBuf,
    counts: Arc<Counts>,
    begun: Begun,
}

impl Pending for Waiting {
    fn final_call(&self) -> Option<&Call> {
        Some(self.begun.call())
    }

    fn identity(&self) -> Identity {
        if self.begun.call().tool == "read_fast" {
            Identity {
                pid: 18,
                launch_id: [4; 16],
                ..IDENTITY
            }
        } else {
            IDENTITY
        }
    }

    fn release(self: Box<Self>, permit: Release<'_>) -> Option<Box<dyn Running>> {
        let receipt = permit.receipt();
        assert_eq!(receipt.identity, self.identity());
        assert_eq!(receipt.run, self.begun.run());
        assert_eq!(receipt.act, self.begun.call().act.id);
        assert_eq!(receipt.revision, self.begun.call().act.rev);
        if self.begun.call().act.kind == Kind::Outward {
            // Capture a real crash boundary after durable launch, before any result.
            fs::copy(&self.journal, self.journal.with_extension("crash")).unwrap();
        }
        self.counts.releases.fetch_add(1, SeqCst);
        self.counts
            .ledger
            .lock()
            .unwrap()
            .push(self.begun.call().tool.clone());
        Some(Box::new(match self.begun.call().tool.as_str() {
            "read_limited" => Process::Limited,
            "stream" => Process::Streaming,
            "notify" => Process::Unknown,
            "read_slow" | "send_slow" => Process::Slow(self.counts),
            "read_fast" => Process::Fast(self.counts),
            _ => Process::Completed,
        }))
    }
}

enum Process {
    Limited,
    Slow(Arc<Counts>),
    Fast(Arc<Counts>),
    Streaming,
    Unknown,
    Completed,
}

impl Running for Process {
    fn finish(&mut self) -> BoxFuture<'_, ActResult> {
        match self {
            Self::Limited => Box::pin(async {
                ActResult::Stopped {
                    gone: true,
                    text: "read limit reached".into(),
                }
            }),
            Self::Slow(batch) => Box::pin(async move {
                batch.first_started.notify_one();
                batch.last_finished.notified().await;
                ActResult::Completed("slow data".into())
            }),
            Self::Fast(batch) => Box::pin(async move {
                batch.first_started.notified().await;
                batch.last_finished.notify_one();
                ActResult::Completed("fast data".into())
            }),
            Self::Streaming => Box::pin(std::future::pending()),
            Self::Unknown => Box::pin(async { ActResult::Unknown }),
            Self::Completed => Box::pin(async { ActResult::Completed("sample data".into()) }),
        }
    }

    fn stop(self: Box<Self>) -> BoxFuture<'static, Stopped> {
        Box::pin(async {
            Stopped {
                gone: true,
                text: "first chunk".into(),
            }
        })
    }
}

impl Tools for Hands {
    fn prerequisites(&self, begun: &Begun) -> Option<Vec<u64>> {
        match begun.call().tool.as_str() {
            "follow_up" => Some(vec![0]),
            "unclear" => None,
            _ => Some(vec![]),
        }
    }

    fn launch(&self, begun: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>> {
        Box::pin(async move {
            assert_eq!(begun.call().args, ARGS);
            self.counts.launches.fetch_add(1, SeqCst);
            let live = self.counts.during_launch.lock().unwrap().take();
            if let Some(live) = live {
                assert_eq!(
                    live.worker_progress(
                        psys_runtime::Module::CRADLE,
                        Err(psys_runtime::Module::CRADLE)
                    )
                    .await,
                    Ok(3)
                );
            }
            Ok(Box::new(Waiting {
                journal: self.journal.clone(),
                counts: self.counts.clone(),
                begun,
            }) as Box<dyn Pending>)
        })
    }

    fn reopen<'a>(&'a self, identity: &'a Identity) -> BoxFuture<'a, Reopened> {
        assert_eq!(identity, &IDENTITY);
        Box::pin(async { Reopened::Gone })
    }

    fn check<'a>(&'a self, gone: Gone<'a>) -> BoxFuture<'a, Effect> {
        assert_eq!(gone.receipt().identity, IDENTITY);
        self.counts.checks.fetch_add(1, SeqCst);
        Box::pin(async { self.counts.checked_effect.unwrap_or(Effect::Unknown) })
    }
}

struct Counted {
    file: FileStore,
    counts: Arc<Counts>,
}

impl Store for Counted {
    fn open(&self, key: SessionKey) -> BoxFuture<'_, Result<Opened, StoreError>> {
        self.file.open(key)
    }

    fn append<'a>(
        &'a self,
        writer: &'a mut Writer,
        after: u64,
        lines: &'a [Json],
    ) -> BoxFuture<'a, Result<u64, StoreError>> {
        Box::pin(async move {
            if self.counts.pause_before_start.load(SeqCst)
                && lines.iter().any(|line| line.0.contains(r#""allowed":["#))
            {
                self.counts.first_started.notify_one();
                self.counts.last_finished.notified().await;
            }
            let seq = self.file.append(writer, after, lines).await?;
            self.counts.syncs.fetch_add(1, SeqCst);
            let pause = *self.counts.pause_after.lock().unwrap();
            if (self.counts.pause_at_receipt.load(SeqCst)
                && lines.iter().any(|line| line.0.contains(r#""launched""#)))
                || pause.is_some_and(|marker| lines.iter().any(|line| line.0.contains(marker)))
            {
                self.counts.first_started.notify_one();
                self.counts.last_finished.notified().await;
            }
            Ok(seq)
        })
    }
}

fn fixture<M: Model + 'static>(path: &Path, script: M, ask: bool) -> (Parts, Arc<M>, Arc<Counts>) {
    fixture_with_store(path, script, ask, std::convert::identity)
}

fn fixture_with_store<M: Model + 'static, S: Store + 'static>(
    path: &Path,
    script: M,
    ask: bool,
    wrap: fn(Counted) -> S,
) -> (Parts, Arc<M>, Arc<Counts>) {
    let model = Arc::new(script);
    let counts = Arc::new(Counts::default());
    let journal = path.to_owned();
    let counter = counts.clone();
    let store = move |_: &SessionKey| {
        let file = FileStore::open(&journal).map_err(|e| StoreError::Unsure(e.to_string()))?;
        Ok(wrap(Counted {
            file,
            counts: counter.clone(),
        }))
    };
    let mut parts = Parts::new(model.clone(), Gate::new(Box::new(Policy { ask })), store);
    parts.hands = Some(Arc::new(Hands {
        journal: path.to_owned(),
        counts: counts.clone(),
    }));
    parts.classify = |name| match name {
        "read" | "stream" | "read_slow" | "read_denied" | "read_fast" | "read_limited" => {
            Kind::Read
        }
        "send" | "send_slow" | "notify" | "follow_up" | "unclear" => Kind::Outward,
        _ => panic!("unexpected tool {name}"),
    };
    (parts, model, counts)
}

async fn run(path: &Path, tool: &'static str, ask: bool, how: How) -> Arc<Counts> {
    let recovering = how == How::Resume;
    let (parts, model, counts) = fixture(path, Script::new(tool, how), ask);
    let expected_kind = (parts.classify)(tool);
    let streaming = tool == "stream";
    let app = Icarus::new(parts);
    let first = (!recovering).then(|| ("go".into(), Delivery::Immediate));
    let live = app.open(key(), opening(tool), how, first).await.unwrap();
    let mut events = live.events();
    let mut question = None;
    let mut closed = false;
    let mut started = false;
    let mut output = false;
    let mut ended = false;
    loop {
        let event = events.recv().await.expect("stream closed before Ended");
        match event.kind {
            EventKind::Question {
                id,
                call_id,
                call,
                reason,
                ..
            } => {
                assert!(question.is_none());
                assert_eq!(call_id, "call_1");
                assert_eq!(call.tool, tool);
                assert_eq!(call.act.kind, expected_kind);
                assert_eq!(call.args, ARGS);
                assert_eq!(counts.launches.load(SeqCst), 0);
                question = Some(id);
                let decision = match reason {
                    Reason::RetryPermission => panic!("no risk was accepted"),
                    Reason::Permission => {
                        assert!(ask && !recovering);
                        assert_eq!(call.tool, "read");
                        assert_eq!(call.act.kind, Kind::Read);
                        Decision::Yes
                    }
                    Reason::Unknown => {
                        assert!(recovering && !ask);
                        assert_eq!(call.act.kind, Kind::Outward);
                        Decision::No
                    }
                };
                assert_eq!(live.answer(id, decision).await, Ok(Status::Taken));
            }
            EventKind::QuestionClosed { id, yes } => {
                assert_eq!(question, Some(id));
                assert!(!closed);
                assert_eq!(yes, ask);
                closed = true;
            }
            EventKind::ToolStarted { call_id, call, .. } => {
                assert!(!started && !recovering);
                assert_eq!(closed, ask);
                assert_eq!(call_id, "call_1");
                assert_eq!(call.tool, tool);
                assert_eq!(call.act.kind, expected_kind);
                assert_eq!(call.args, ARGS);
                started = true;
                if streaming {
                    assert_eq!(live.stop().await, Ok(psys_runtime::Stopped::Stopped));
                }
            }
            EventKind::ToolOutput { call_id, text } => {
                assert!((started || recovering) && !output);
                assert_eq!(call_id, "call_1");
                if streaming {
                    assert_eq!(text.strip_suffix("\n[tool stopped]"), Some("first chunk"));
                } else if !recovering {
                    assert_eq!(text, "sample data");
                }
                output = true;
            }
            EventKind::ToolEnded { call_id, how } => {
                assert!(output && !ended);
                assert_eq!(call_id, "call_1");
                let expected = if recovering {
                    Outcome::Unknown
                } else if streaming {
                    Outcome::Cut
                } else {
                    Outcome::Done
                };
                assert_eq!(how, expected);
                ended = true;
            }
            EventKind::Ended { answer, .. } => {
                assert!(ended);
                assert_eq!(answer.as_deref(), (!streaming).then_some("finished"));
                assert_eq!(closed, question.is_some());
                break;
            }
            EventKind::Failure(error) => panic!("{error}"),
            _ => {}
        }
    }
    live.close().await.unwrap();
    assert_eq!(
        model.sends.load(SeqCst),
        if recovering || streaming { 1 } else { 2 }
    );
    assert_eq!(counts.launches.load(SeqCst), usize::from(!recovering));
    assert_eq!(counts.releases.load(SeqCst), usize::from(!recovering));
    counts
}

async fn next_action(events: &mut Events) -> EventKind {
    loop {
        match events.recv().await.expect("event stream closed").kind {
            EventKind::Used(_)
            | EventKind::Text(_)
            | EventKind::Progress { .. }
            | EventKind::Placed { .. }
            | EventKind::ToolOutput { .. } => {}
            action => return action,
        }
    }
}

#[tokio::test]
async fn overlapping_reads_keep_the_denied_middle_result_in_proposal_order() {
    let dir = tempfile::tempdir().unwrap();
    let script = Script::new("read_slow", How::Create);
    let (parts, model, counts) = fixture(&dir.path().join("chat"), script, false);
    let mut settings = opening("read_slow");
    for name in ["read_denied", "read_fast"] {
        settings.tools.extend(opening(name).tools);
        settings.grant.tools.push(name.into());
    }
    timeout(Duration::from_secs(5), async {
        let first = Some(("go".into(), Delivery::Immediate));
        let live = Icarus::new(parts)
            .open(key(), settings, How::Create, first)
            .await
            .unwrap();
        let mut events = live.events();
        let mut outcomes = Vec::new();
        loop {
            match next_action(&mut events).await {
                EventKind::ToolStarted { call, .. } => assert_eq!(call.act.kind, Kind::Read),
                EventKind::ToolEnded { call_id, how } => outcomes.push((call_id, how)),
                EventKind::Ended { answer, .. } => {
                    assert_eq!(answer.as_deref(), Some("batch finished"));
                    break;
                }
                other => panic!("unexpected batch event: {other:?}"),
            }
        }
        live.close().await.unwrap();
        assert_eq!(
            outcomes,
            [
                ("first".to_owned(), Outcome::Done),
                ("middle".to_owned(), Outcome::Blocked),
                ("last".to_owned(), Outcome::Done),
            ]
        );
        assert_eq!(counts.launches.load(SeqCst), 2);
        assert_eq!(counts.releases.load(SeqCst), 2);
        assert_eq!(model.sends.load(SeqCst), 2);
    })
    .await
    .expect("allowed reads did not overlap or the batch stalled");
}

#[tokio::test]
async fn unknown_outward_result_requires_consent_for_a_new_call_id_even_when_allowed() {
    let dir = tempfile::tempdir().unwrap();
    let script = Script::new("notify", How::Create);
    let (parts, _, counts) = fixture(&dir.path().join("chat"), script, false);
    timeout(Duration::from_secs(5), async {
        let first = Some(("go".into(), Delivery::Immediate));
        let live = Icarus::new(parts)
            .open(key(), opening("notify"), How::Create, first)
            .await
            .unwrap();
        let mut events = live.events();
        let EventKind::ToolStarted { call_id, call, .. } = next_action(&mut events).await else {
            panic!("expected automatic launch");
        };
        assert_eq!(call_id, "call_1");
        assert_eq!(call.act.kind, Kind::Outward);
        assert_eq!(
            next_action(&mut events).await,
            EventKind::ToolEnded {
                call_id,
                how: Outcome::Unknown
            }
        );
        let EventKind::Question {
            id,
            call_id,
            call: retry,
            reason,
            ..
        } = next_action(&mut events).await
        else {
            panic!("expected a question before repeating the outward action");
        };
        assert_eq!(reason, Reason::Unknown);
        assert_eq!(call_id, "call_2");
        assert_eq!(retry.tool, call.tool);
        assert_eq!(retry.args, call.args);
        assert_eq!(live.answer(id, Decision::No).await, Ok(Status::Taken));
        assert_eq!(
            next_action(&mut events).await,
            EventKind::QuestionClosed { id, yes: false }
        );
        assert_eq!(
            next_action(&mut events).await,
            EventKind::ToolEnded {
                call_id,
                how: Outcome::Unknown
            }
        );
        assert!(matches!(
            next_action(&mut events).await,
            EventKind::Ended {
                answer: Some(_),
                ..
            }
        ));
        live.close().await.unwrap();
        assert_eq!(counts.launches.load(SeqCst), 1);
        assert_eq!(counts.releases.load(SeqCst), 1);
    })
    .await
    .expect("repeat decision stalled");
}

#[tokio::test]
async fn resumed_permission_keeps_the_question_and_proposal_and_accepts_yes_once() {
    let dir = tempfile::tempdir().unwrap();
    let script = Script::new("read", How::Create);
    let (parts, model, counts) = fixture(&dir.path().join("chat"), script, true);
    let app = Icarus::new(parts);
    timeout(Duration::from_secs(5), async {
        let first = Some(("go".into(), Delivery::Immediate));
        let live = app
            .open(key(), opening("read"), How::Create, first)
            .await
            .unwrap();
        let question = next_action(&mut live.events()).await;
        live.close().await.unwrap();

        let resumed = app
            .open(key(), opening("read"), How::Resume, None)
            .await
            .unwrap();
        let mut events = resumed.events();
        assert_eq!(next_action(&mut events).await, question);
        let EventKind::Question {
            id,
            call_id,
            call,
            proposed,
            reason,
        } = question
        else {
            panic!("expected a pending permission question");
        };
        assert_eq!(reason, Reason::Permission);
        assert_eq!(call_id, "call_1");
        assert_ne!(proposed, 0);
        assert_eq!(counts.launches.load(SeqCst), 0);
        counts.pause_before_start.store(true, SeqCst);
        assert_eq!(resumed.answer(id, Decision::Yes).await, Ok(Status::Taken));
        // The decision is accepted but its start record has not reached disk.
        counts.first_started.notified().await;
        assert_eq!(counts.launches.load(SeqCst), 0);
        assert_eq!(counts.releases.load(SeqCst), 0);
        counts.last_finished.notify_one();
        assert_eq!(resumed.answer(id, Decision::Yes).await, Ok(Status::Late));
        assert_eq!(
            next_action(&mut events).await,
            EventKind::QuestionClosed { id, yes: true }
        );
        assert_eq!(
            next_action(&mut events).await,
            EventKind::ToolStarted {
                call_id: call_id.clone(),
                call,
                proposed
            }
        );
        assert_eq!(
            next_action(&mut events).await,
            EventKind::ToolEnded {
                call_id,
                how: Outcome::Done
            }
        );
        assert!(matches!(
            next_action(&mut events).await,
            EventKind::Ended {
                answer: Some(_),
                ..
            }
        ));
        resumed.close().await.unwrap();
        assert_eq!(counts.launches.load(SeqCst), 1);
        assert_eq!(counts.releases.load(SeqCst), 1);
        assert_eq!(model.sends.load(SeqCst), 2);
    })
    .await
    .expect("resuming a pending permission stalled");
}

#[tokio::test]
async fn live_stop_preserves_partial_output_before_tool_ended() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat");
    timeout(
        Duration::from_secs(5),
        run(&path, "stream", false, How::Create),
    )
    .await
    .expect("stopping the stream stalled");
}

#[tokio::test]
async fn read_waits_for_human_approval_before_release() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat");
    timeout(
        Duration::from_secs(5),
        run(&path, "read", true, How::Create),
    )
    .await
    .expect("approval or final answer stalled");
}

#[tokio::test]
async fn auto_allowed_read_counts_successful_journal_appends() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat");
    let counts = timeout(
        Duration::from_secs(5),
        run(&path, "read", false, How::Create),
    )
    .await
    .expect("automatic read stalled");
    let syncs = counts.syncs.load(SeqCst);
    // FileStore writes one physical line per synced batch, regardless of
    // how many logical records the driver groups into it.
    let journal = fs::read_to_string(path).unwrap();
    assert_eq!(syncs, 11);
    let first = journal.lines().next().unwrap();
    for kind in ["opened", "words", "loop"] {
        assert!(first.contains(&format!(r#"\"kind\":\"{kind}\""#)));
    }
    assert!(first.contains(r#"\"event\":\"go\""#));
    assert_eq!(syncs, journal.lines().count());
    eprintln!("auto-allowed read from creation through final answer: {syncs} journal appends");
}

#[tokio::test]
async fn resumed_outward_call_reports_unknown_without_repeating_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat");
    timeout(Duration::from_secs(5), async {
        run(&path, "send", false, How::Create).await;
        let crash = path.with_extension("crash");
        let counts = run(&crash, "send", false, How::Resume).await;
        assert_eq!(counts.checks.load(SeqCst), 1);
    })
    .await
    .expect("outward recovery stalled");
}

#[tokio::test]
async fn no_plugs_and_no_approval_never_release_an_outward_action() {
    let dir = tempfile::tempdir().unwrap();
    let (parts, _, counts) = fixture(
        &dir.path().join("chat"),
        Script::new("send", How::Create),
        true,
    );
    let app = Icarus::new(parts);
    for how in [How::Create, How::Resume] {
        let first = (how == How::Create).then(|| ("go".into(), Delivery::Immediate));
        let live = app.open(key(), opening("send"), how, first).await.unwrap();
        let question = next_action(&mut live.events()).await;
        assert!(matches!(question, EventKind::Question { call, .. }
            if call.act.kind == Kind::Outward && call.args == ARGS));
        live.close().await.unwrap();
        assert_eq!(counts.launches.load(SeqCst), 0);
        assert_eq!(counts.releases.load(SeqCst), 0);
    }
}
