// SPDX-License-Identifier: AGPL-3.0-only
mod common;

use psys_outlets::{
    BoxFuture, Store,
    model::{Answering, Model},
    store::{Opened, StoreError, Writer},
};
use psys_permission::{Gate, Rules};
use psys_runtime::{Error, EventKind, How, Icarus, Live, Parts, Stopped as StopReport};
use psys_session_journal::{Begun, FileStore, tools::*};
use psys_types::*;
use std::{
    future::pending,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    },
};
use tokio::{runtime::Builder, sync::Notify, time::Duration};

const ID: Identity = Identity {
    pid: 17,
    start_time: 45,
    launch_id: [3; 16],
};

// Dropping this runtime abandons the writer and all tasks without calling close.
fn host(scenario: impl Future<Output = ()>) {
    Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
        .block_on(async {
            tokio::time::timeout(Duration::from_secs(5), scenario)
                .await
                .expect("recovery stalled")
        });
}

struct Allow;
impl Rules for Allow {
    fn may(&self, _: &SessionKey, _: &Call, _: bool) -> Option<bool> {
        Some(true)
    }
}

struct Process(Option<Arc<Notify>>);

impl Pending for Process {
    fn identity(&self) -> Identity {
        ID
    }
    fn release(self: Box<Self>, permit: Release<'_>) -> Option<Box<dyn Running>> {
        assert_eq!(permit.receipt().identity, ID);
        Some(self)
    }
}

impl Running for Process {
    fn finish(&mut self) -> BoxFuture<'_, ActResult> {
        Box::pin(pending())
    }
    fn stop(self: Box<Self>) -> BoxFuture<'static, Stopped> {
        Box::pin(async move {
            if let Some(signal) = self.0 {
                signal.notify_one();
                return pending().await;
            }
            Stopped {
                gone: false,
                text: "partial".into(),
            }
        })
    }
}

#[derive(Default)]
struct Adapter {
    stopping: Option<Arc<Notify>>,
    launched: AtomicBool,
    exited: AtomicBool,
    confirmed: AtomicBool,
    sends: AtomicUsize,
}

impl Tools for Adapter {
    fn launch(&self, _: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>> {
        assert!(!self.launched.swap(true, SeqCst), "worker relaunched");
        Box::pin(async { Ok(Box::new(Process(self.stopping.clone())) as Box<dyn Pending>) })
    }
    fn reopen<'a>(&'a self, identity: &'a Identity) -> BoxFuture<'a, Reopened> {
        Box::pin(async move {
            assert_eq!(identity, &ID);
            if self.exited.load(SeqCst) {
                self.confirmed.store(true, SeqCst);
                Reopened::Gone
            } else {
                Reopened::CannotTell
            }
        })
    }
    fn check<'a>(&'a self, _: Gone<'a>) -> BoxFuture<'a, Effect> {
        Box::pin(async { Effect::Unknown })
    }
}

struct Pieces(std::array::IntoIter<Piece, 2>);
impl Answering for Pieces {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async { self.0.next().map(Ok) })
    }
}

impl Model for Adapter {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        common::render(request)
    }
    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async move {
            let pieces = match self.sends.fetch_add(1, SeqCst) {
                0 => {
                    assert_eq!(common::input(wire), "go");
                    let call = Block::Call {
                        item_id: None,
                        id: "first".into(),
                        tool: "task".into(),
                        args: Json("{}".into()),
                    };
                    [Piece::Block(call), Piece::End(Stop::Calls)]
                }
                1 => {
                    assert!(self.confirmed.load(SeqCst), "sent before confirming exit");
                    let body: serde_json::Value = serde_json::from_slice(&wire.bytes).unwrap();
                    let last = body["messages"].as_array().unwrap().last().unwrap();
                    assert_eq!(last["role"], "user");
                    let blocks = last["content"].as_array().unwrap();
                    assert_eq!(blocks.last().unwrap()["text"], "next");
                    assert_eq!(
                        body["messages"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .flat_map(|m| m["content"].as_array().unwrap())
                            .filter(|b| b["text"] == "next")
                            .count(),
                        1
                    );
                    [Piece::Text("done".into()), Piece::End(Stop::Done)]
                }
                _ => panic!("repeated request"),
            };
            Ok(Box::new(Pieces(pieces.into_iter())) as Box<dyn Answering>)
        })
    }
}

struct Journal {
    file: FileStore,
    stop_saved: Arc<Notify>,
}

impl Store for Journal {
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
            let end = self.file.append(writer, after, lines).await?;
            if lines.iter().any(|line| {
                let raw: serde_json::Value = serde_json::from_str(&line.0).unwrap();
                raw["item"]["data"]["event"] == "stop"
            }) {
                self.stop_saved.notify_one();
            }
            Ok(end)
        })
    }
}

struct Session {
    _dir: tempfile::TempDir,
    stop_saved: Arc<Notify>,
    adapter: Arc<Adapter>,
    app: Icarus,
    opening: Opening,
}

impl Session {
    fn new(kind: Kind, stopping: Option<Arc<Notify>>) -> Self {
        Self::with_auto_resume(kind, stopping, true)
    }

    fn with_auto_resume(kind: Kind, stopping: Option<Arc<Notify>>, auto_resume: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chat");
        let adapter = Arc::new(Adapter {
            stopping,
            ..Default::default()
        });
        let stop_saved = Arc::new(Notify::new());
        let signal = stop_saved.clone();
        let mut parts = Parts::new(adapter.clone(), Gate::new(Box::new(Allow)), move |_| {
            Ok(Journal {
                file: FileStore::open(&path).map_err(|e| StoreError::Unsure(e.to_string()))?,
                stop_saved: signal.clone(),
            })
        });
        parts.auto_resume = auto_resume;
        parts.hands = Some(adapter.clone());
        if kind == Kind::Read {
            parts.classify = |_| Kind::Read;
        }
        let opening = Opening {
            affinity: SessionKey {
                owner: Owner::new("app", "reader", "guide").unwrap(),
                name: "chat".into(),
            },
            format: Format::Messages,
            model: "script".into(),
            effort: "low".into(),
            thinking: None,
            max_output: 64,
            lane: Lane("chat".into()),
            fixed: "Answer briefly.".into(),
            tail: String::new(),
            tools: vec![Tool {
                name: "task".into(),
                about: "Run a task.".into(),
                schema: Json(r#"{"type":"object","properties":{}}"#.into()),
            }],
            shape: None,
            grant: ChildGrant {
                folder: "/work".into(),
                tools: vec!["task".into()],
                limits: Limits {
                    turns: 4,
                    retries: 1,
                    deaths: 2,
                    all_deaths: 3,
                    ms: 5000,
                },
            },
            parent: None,
        };
        Self {
            _dir: dir,
            stop_saved,
            adapter,
            app: Icarus::new(parts),
            opening,
        }
    }

    async fn open(&self, how: How, words: Option<&str>) -> Result<Live, Error> {
        let first = words.map(|s| (s.into(), Delivery::Immediate));
        let key = self.opening.affinity.clone();
        self.app.open(key, self.opening.clone(), how, first).await
    }

    async fn start(&self) -> (Live, Act) {
        let live = self.open(How::Create, Some("go")).await.unwrap();
        let mut events = live.events();
        loop {
            match events.recv().await.unwrap().kind {
                EventKind::ToolStarted { call, .. } => return (live, call.act),
                EventKind::Used(_) => {}
                other => panic!("expected worker launch, got {other:?}"),
            }
        }
    }

    fn crash_during_stop(&self, stopping: &Notify) {
        host(async {
            let (live, _) = self.start().await;
            tokio::select! {
                result = live.stop() => panic!("stop returned before worker exit: {result:?}"),
                // The stop signal precedes the write. Crash after both, while
                // the worker is still blocked and the stop remains unfinished.
                _ = async { tokio::join!(stopping.notified(), self.stop_saved.notified()) } => {}
            }
        });
    }

    async fn guarded(&self, interrupted: bool) {
        let live = self.open(How::Resume, None).await.unwrap();
        if interrupted {
            let mut events = live.events();
            let mut returned = vec![];
            let mut outcomes = vec![];
            loop {
                match events.recv().await.unwrap().kind {
                    EventKind::ToolEnded { how, .. } => outcomes.push(how),
                    EventKind::Unread {
                        delivery, placed, ..
                    } => returned.push((delivery, placed)),
                    EventKind::Ended { why, .. } => {
                        assert_eq!(why, "StillRunning");
                        break;
                    }
                    EventKind::ToolOutput { .. } => {}
                    other => panic!("unexpected event: {other:?}"),
                }
            }
            assert_eq!(outcomes, [psys_types::How::Cut]);
            assert_eq!(returned, [(Delivery::Immediate, false)]);
        }
        assert!(matches!(live.stop().await, Err(Error::Failure(reason))
            if reason.contains("could not be confirmed as ended")));
        live.close().await.unwrap();
        assert_eq!(self.adapter.sends.load(SeqCst), 1);
    }

    async fn resume(&self, words: Option<&str>, endings: &[(RunId, &str)]) {
        self.adapter.exited.store(true, SeqCst);
        let live = self.open(How::Resume, words).await.unwrap();
        assert!(self.adapter.confirmed.load(SeqCst));
        let mut events = live.events();
        for &(run, reason) in endings {
            loop {
                let event = events.recv().await.unwrap();
                match event.kind {
                    EventKind::Ended { why, answer } => {
                        assert_eq!((event.run, why.as_str()), (run, reason));
                        assert_eq!(answer.as_deref(), (reason == "Answer").then_some("done"));
                        break;
                    }
                    EventKind::Failure(error) => panic!("{error}"),
                    _ => {}
                }
            }
        }
        live.close().await.unwrap();
    }
}

#[test]
fn interrupted_read_opens_and_returns_words_once_without_restarting_the_worker() {
    let stopping = Arc::new(Notify::new());
    let session = Session::new(Kind::Read, Some(stopping.clone()));
    host(async {
        let (live, _) = session.start().await;
        live.say("next", Delivery::Immediate).await.unwrap();
        stopping.notified().await;
    });
    host(session.guarded(true));
    host(session.guarded(false));
    host(session.resume(Some("next"), &[(RunId(2), "Answer")]));
}

#[test]
fn still_running_outward_worker_blocks_the_old_handle_and_guards_reopening() {
    let session = Session::new(Kind::Outward, None);
    host(async {
        let (live, act) = session.start().await;
        assert_eq!(live.stop().await, Ok(StopReport::StillRunning(vec![act])));
        assert_eq!(
            live.say("next", Delivery::Immediate).await,
            Err(Error::Busy)
        );
    });
    host(session.guarded(false));
    host(session.resume(Some("next"), &[(RunId(2), "Answer")]));
}

#[test]
fn opening_with_words_finishes_interrupted_stop_then_answers_in_a_new_run() {
    let stopping = Arc::new(Notify::new());
    let session = Session::new(Kind::Outward, Some(stopping.clone()));
    session.crash_during_stop(&stopping);
    host(session.resume(Some("next"), &[(RunId(1), "Stopped"), (RunId(2), "Answer")]));
}

#[test]
fn second_stop_confirms_late_exit_of_the_reported_worker() {
    let session = Session::new(Kind::Outward, None);
    host(async {
        let (live, act) = session.start().await;
        assert_eq!(live.stop().await, Ok(StopReport::StillRunning(vec![act])));
        session.adapter.exited.store(true, SeqCst);
        assert_eq!(live.stop().await, Ok(StopReport::Stopped));
        assert!(session.adapter.confirmed.load(SeqCst));
        live.close().await.unwrap();
    });
}

#[test]
fn deferred_stop_rechecks_a_worker_after_a_crash_during_stop() {
    let stopping = Arc::new(Notify::new());
    let session = Session::with_auto_resume(Kind::Outward, Some(stopping.clone()), false);
    session.crash_during_stop(&stopping);
    host(async {
        let live = session.open(How::Resume, None).await.unwrap();
        assert!(matches!(live.stop().await, Err(Error::Failure(_))));
        session.adapter.exited.store(true, SeqCst);
        assert_eq!(live.stop().await, Ok(StopReport::Stopped));
        assert!(session.adapter.confirmed.load(SeqCst));
        live.close().await.unwrap();
        assert_eq!(session.adapter.sends.load(SeqCst), 1);
    });
}
