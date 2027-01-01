// SPDX-License-Identifier: AGPL-3.0-only
//! A core without Psyche Core runs workers through the kit alone: it narrows
//! them, routes their model, stops one of them and reads what each one did.
use psys_kit::children::{WorkerMode, WorkerModel, WorkerReceipt, WorkerSpec, receipts};
use psys_outlets::{
    BoxFuture,
    model::{Answering, Model},
    store::StoreError,
    wire,
};
use psys_permission::{Gate, Rules};
use psys_runtime::{EventKind, How as Open, Icarus, Live, Parts, Status};
use psys_session_journal::{
    Begun, Sessions,
    tools::{Effect, Gone, Identity, Pending, Release, Reopened, Running, Stopped, Tools},
};
use psys_types::*;
use std::{path::Path, sync::Arc, time::Duration};

struct Allow;
impl Rules for Allow {
    fn may(&self, _: &SessionKey, _: &Call, _: bool) -> Option<bool> {
        Some(true)
    }
}

/// Every tool answers at once. `boat` never does until it is stopped.
struct Dock;
struct Job(bool);
impl Tools for Dock {
    fn launch(&self, begun: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>> {
        let endless = begun.call().tool == "boat";
        Box::pin(async move { Ok(Box::new(Job(endless)) as Box<dyn Pending>) })
    }
    fn reopen<'a>(&'a self, _: &'a Identity) -> BoxFuture<'a, Reopened> {
        Box::pin(async { Reopened::Gone })
    }
    fn check<'a>(&'a self, _: Gone<'a>) -> BoxFuture<'a, Effect> {
        Box::pin(async { Effect::Unknown })
    }
}
impl Pending for Job {
    fn identity(&self) -> Identity {
        Identity {
            pid: 42,
            start_time: 1,
            launch_id: [3; 16],
        }
    }
    fn release(self: Box<Self>, _: Release<'_>) -> Option<Box<dyn Running>> {
        Some(self)
    }
}
impl Running for Job {
    fn finish(&mut self) -> BoxFuture<'_, ActResult> {
        Box::pin(async move {
            if self.0 {
                std::future::pending::<()>().await;
            }
            ActResult::Completed("depth 12".into())
        })
    }
    fn stop(self: Box<Self>) -> BoxFuture<'static, Stopped> {
        Box::pin(async {
            Stopped {
                gone: true,
                text: String::new(),
            }
        })
    }
}

struct Reply(std::vec::IntoIter<Piece>);
impl Answering for Reply {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async { self.0.next().map(Ok) })
    }
}

/// The parent starts `specs` together. Each worker calls the tool its task
/// names, then reports.
struct Script(Vec<WorkerSpec>);
impl Model for Script {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        wire::wire(request, Format::Messages, "harbor")
    }
    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async move {
            let body: serde_json::Value = serde_json::from_slice(&wire.bytes).unwrap();
            let call = |id: &str, tool: &str, args: String| {
                Piece::Block(Block::Call {
                    id: id.into(),
                    item_id: None,
                    tool: tool.into(),
                    args: Json(args),
                })
            };
            let words = body["messages"][0]["content"][0]["text"].as_str().unwrap();
            let first = body["messages"].as_array().unwrap().len() == 1;
            let pieces = match (words, first) {
                ("start", true) => {
                    assert_eq!(body["model"], "captain");
                    let mut calls: Vec<_> = (self.0.iter())
                        .map(|spec| call(&spec.name, "delegate", spec.args()))
                        .collect();
                    calls.push(Piece::End(Stop::Calls));
                    calls
                }
                ("start", false) => vec![Piece::Text("all back".into()), Piece::End(Stop::Done)],
                (task, true) => {
                    let tool = task.rsplit(' ').next().unwrap();
                    vec![call("act", tool, "{}".into()), Piece::End(Stop::Calls)]
                }
                (task, false) => {
                    let text = format!("{}: {task}", body["model"].as_str().unwrap());
                    vec![Piece::Text(text), Piece::End(Stop::Done)]
                }
            };
            Ok(Box::new(Reply(pieces.into_iter())) as Box<dyn Answering>)
        })
    }
}

fn parent() -> SessionKey {
    SessionKey {
        owner: Owner::new("harbor", "keeper", "captain").unwrap(),
        name: "watch".into(),
    }
}

fn opening(dir: &Path) -> Opening {
    let mut tools: Vec<_> = ["chart", "boat", "paint"]
        .map(|name| Tool {
            name: name.into(),
            about: format!("Use the {name}."),
            schema: Json(r#"{"type":"object"}"#.into()),
        })
        .into();
    tools.push(psys_runtime::delegate_tool());
    Opening {
        affinity: parent(),
        format: Format::Messages,
        model: "captain".into(),
        effort: "low".into(),
        thinking: None,
        max_output: 128,
        lane: Lane("harbor".into()),
        fixed: "Keep the harbor.".into(),
        tail: String::new(),
        shape: None,
        parent: None,
        grant: ChildGrant {
            folder: dir.canonicalize().unwrap().to_str().unwrap().into(),
            tools: tools.iter().map(|t| t.name.clone()).collect(),
            limits: Limits {
                turns: 10,
                retries: 1,
                deaths: 2,
                all_deaths: 3,
                ms: 60_000,
            },
        },
        tools,
    }
}

async fn open(dir: &Path, specs: Vec<WorkerSpec>) -> (Live, Sessions) {
    open_with(dir, specs, |_| {}).await
}

async fn open_with(
    dir: &Path,
    specs: Vec<WorkerSpec>,
    change: impl FnOnce(&mut Parts),
) -> (Live, Sessions) {
    let db = Sessions::at(dir.join("sessions"));
    let sessions = db.clone();
    let mut parts = Parts::new(
        Arc::new(Script(specs)),
        Gate::new(Box::new(Allow)),
        move |key| {
            match sessions.resume(key) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => sessions.create(key),
                other => other,
            }
            .map_err(|e| StoreError::Unsure(e.to_string()))
        },
    );
    parts.classify = |name| match name {
        "delegate" => Kind::Child,
        "chart" => Kind::Read,
        _ => Kind::Outward,
    };
    parts.hands = Some(Arc::new(Dock));
    parts.child_hands = Some(Arc::new(|_, _| Ok(Arc::new(Dock))));
    parts.child_model = Some(Arc::new(|opening, spec| {
        // Only this one is on offer. Any other name keeps the parent's model.
        let known = spec.model.as_deref() == Some("deckhand");
        let deckhand = || WorkerModel {
            format: opening.format,
            model: "deckhand".into(),
            effort: spec.effort.clone().unwrap_or_default(),
            thinking: None,
            connection: None,
        };
        known.then(deckhand).ok_or("model not configured")
    }));
    change(&mut parts);
    let first = Some(("start".to_owned(), Delivery::Immediate));
    let live = Icarus::new(parts)
        .open(parent(), opening(dir), Open::Create, first)
        .await
        .unwrap();
    (live, db)
}

async fn answered(live: &Live) {
    let mut events = live.events_after(0);
    let end = async {
        loop {
            match events.recv().await.unwrap().kind {
                EventKind::Ended { answer, .. } => break answer,
                EventKind::Failure(cause) => panic!("{cause}"),
                _ => {}
            }
        }
    };
    let answer = tokio::time::timeout(Duration::from_secs(10), end).await;
    assert_eq!(answer.unwrap().as_deref(), Some("all back"));
}

fn spec(name: &str, task: &str, mode: Option<WorkerMode>) -> WorkerSpec {
    WorkerSpec {
        mode,
        ..WorkerSpec::new(name, task)
    }
}

#[tokio::test]
async fn a_core_reads_the_grant_model_summary_and_acts_of_each_worker() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("pier")).unwrap();
    let mut reader = spec("reader", "study chart", Some(WorkerMode::ReadOnly));
    reader.role = Some("surveyor".into());
    reader.folder = Some("pier".into());
    reader.model = Some("deckhand".into());
    let mut painter = spec("painter", "use paint", Some(WorkerMode::Edit));
    painter.model = Some("nobody".into());
    // A reader that reaches for a change it was not given is blocked.
    let sneak = spec("sneak", "use paint", Some(WorkerMode::ReadOnly));
    let specs = vec![reader, painter, sneak];
    let (live, db) = open(dir.path(), specs.clone()).await;
    answered(&live).await;
    live.close().await.unwrap();

    let all = receipts(&db, &parent()).unwrap();
    let [reader, painter, sneak]: [WorkerReceipt; 3] = all.try_into().unwrap();
    assert_eq!(reader.spec.as_ref(), Some(&specs[0]));
    assert_eq!(reader.grant.tools, ["chart"]);
    assert!(reader.grant.folder.ends_with("/pier"));
    assert_eq!(reader.how, Some(ChildHow::Done));
    assert_eq!(reader.model.as_deref(), Some("deckhand"));
    assert_eq!(
        reader.summary,
        "deckhand: Your role: surveyor\n\nYou are already inside the project's \"pier\" folder. Paths start there.\n\nstudy chart"
    );
    assert_eq!(reader.usage.calls, 2);
    let acts = |r: &WorkerReceipt| {
        (r.evidence.iter())
            .map(|act| (act.tool.clone(), act.how))
            .collect::<Vec<_>>()
    };
    assert_eq!(acts(&reader), [("chart".to_owned(), How::Done)]);

    assert_eq!(painter.grant.tools, ["chart", "boat", "paint"]);
    assert_eq!(painter.model.as_deref(), Some("captain"));
    assert_eq!(acts(&painter), [("paint".to_owned(), How::Done)]);

    assert_eq!(sneak.grant.tools, ["chart"]);
    assert_eq!(acts(&sneak), [("paint".to_owned(), How::Blocked)]);
}

#[tokio::test]
async fn stopping_one_worker_leaves_its_sibling_and_the_parent_running() {
    let dir = tempfile::tempdir().unwrap();
    let specs = vec![
        spec("stuck", "use boat", None),
        spec("reader", "study chart", None),
    ];
    let (live, db) = open(dir.path(), specs).await;
    let stuck = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let all = receipts(&db, &parent()).unwrap();
            // The sibling has settled, and the stuck one has asked for its tool.
            if let [stuck, reader] = all.as_slice()
                && reader.how == Some(ChildHow::Done)
                && stuck.usage.calls == 1
            {
                assert_eq!(stuck.how, None);
                break stuck.worker.name.clone();
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(live.stop_child("nobody").await, Ok(Status::Late));
    assert_eq!(live.stop_child(stuck.clone()).await, Ok(Status::Taken));
    answered(&live).await;
    assert_eq!(live.stop_child(stuck).await, Ok(Status::Late));
    live.close().await.unwrap();

    let all = receipts(&db, &parent()).unwrap();
    assert_eq!(all[0].how, Some(ChildHow::Cut));
    assert_eq!(all[0].summary, "");
    assert!(all[0].evidence.iter().all(|act| act.how != How::Done));
    assert_eq!(all[1].how, Some(ChildHow::Done));
}

/// As long as a kit's name may be.
const PAINTING: &str = "painting-the-hull-below-the-waterline-and-every-rail-above-it-64";

#[tokio::test]
async fn a_worker_opens_with_the_kit_its_call_names() {
    let dir = tempfile::tempdir().unwrap();
    let with = |name: &str, task: &str, kit: Option<&str>| WorkerSpec {
        kit: kit.map(Into::into),
        ..WorkerSpec::new(name, task)
    };
    let mut narrow = with("narrow", "study chart", Some(PAINTING));
    narrow.mode = Some(WorkerMode::ReadOnly);
    let specs = vec![
        with("painter", "use paint", Some(PAINTING)),
        narrow,
        with("plain", "study chart", None),
        with("lost", "study chart", Some("sailing")),
    ];
    let worker = |fixed: &str, tools: &[&str]| psys_runtime::Worker {
        fixed: fixed.into(),
        kit_tools: Some(tools.iter().map(|&t| t.into()).collect()),
    };
    let (live, db) = open_with(dir.path(), specs, |parts| {
        parts.worker = Some(worker("Read charts.", &["chart"]));
        parts.kit_workers = [(PAINTING.into(), worker("Paint.", &["chart", "paint"]))].into();
    })
    .await;
    answered(&live).await;
    live.close().await.unwrap();

    // An unknown kit starts nothing.
    let all = receipts(&db, &parent()).unwrap();
    let [painter, narrow, plain]: [WorkerReceipt; 3] = all.try_into().unwrap();
    let fixed = |receipt: &WorkerReceipt| {
        let items = db.entries(&receipt.worker).unwrap().items;
        match &items[0].event {
            psys_types::Entry::Opened(opening) => opening.fixed.clone(),
            _ => panic!("no opening"),
        }
    };
    assert_eq!(fixed(&painter), "Paint.");
    assert_eq!(painter.grant.tools, ["chart", "paint"]);
    assert_eq!(painter.evidence[0].how, How::Done);
    assert_eq!(fixed(&narrow), "Paint.");
    assert_eq!(narrow.grant.tools, ["chart"]);
    assert_eq!(fixed(&plain), "Read charts.");
    assert_eq!(plain.grant.tools, ["chart"]);
    for receipt in [&painter, &narrow, &plain] {
        assert_eq!(receipt.how, Some(ChildHow::Done));
    }
}
