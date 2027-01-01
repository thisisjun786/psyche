// SPDX-License-Identifier: AGPL-3.0-only
#[path = "delegation/brief.rs"]
mod brief;
mod common;
#[path = "delegation/parallel.rs"]
mod parallel;
#[path = "delegation/refusal.rs"]
mod refusal;
#[path = "delegation/status.rs"]
mod status;

use psys_outlets::{
    BoxFuture, Store,
    model::{Answering, Model},
    store::{Opened, StoreError, Writer},
};
use psys_permission::{Gate, Rules};
use psys_runtime::{EventKind, How, Icarus, Parts};
use psys_session_journal::{FileStore, Session};
use psys_types::*;
use std::{
    fs,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::timeout;

const CRASH: &str = "ICARUS_DELEGATION_CRASH";

struct Disk(FileStore, bool);
impl Store for Disk {
    fn open(&self, key: SessionKey) -> BoxFuture<'_, Result<Opened, StoreError>> {
        self.0.open(key)
    }
    fn append<'a>(
        &'a self,
        w: &'a mut Writer,
        after: u64,
        lines: &'a [Json],
    ) -> BoxFuture<'a, Result<u64, StoreError>> {
        Box::pin(async move {
            let seq = self.0.append(w, after, lines).await?;
            if let Ok(point) = std::env::var(CRASH) {
                for line in lines {
                    let v: serde_json::Value = serde_json::from_str(&line.0).unwrap();
                    let stage = if v["allowed"].is_array() {
                        "allowed"
                    } else {
                        v["item"]["kind"].as_str().unwrap_or("")
                    };
                    if stage == point && self.1 == matches!(stage, "opened" | "ended" | "answer") {
                        fs::write("stage", stage).unwrap();
                        fs::rename("stage", "synced").unwrap();
                        std::thread::park_timeout(Duration::from_secs(15));
                        panic!("test process was not killed");
                    }
                }
            }
            Ok(seq)
        })
    }
}

struct Policy;
impl Rules for Policy {
    fn may(&self, _: &SessionKey, call: &Call, _: bool) -> Option<bool> {
        assert_eq!(call.act.kind, Kind::Child);
        Some(true)
    }
}

struct Reply(std::vec::IntoIter<Piece>);
impl Answering for Reply {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async { self.0.next().map(Ok) })
    }
}
#[derive(Default)]
struct Script(Mutex<Vec<Wire>>);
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
            let input = common::input(wire);
            let messages =
                serde_json::from_slice::<serde_json::Value>(&wire.bytes).unwrap()["messages"]
                    .as_array()
                    .unwrap()
                    .len();
            let pieces = if input.ends_with("inspect") {
                vec![Piece::Text("bridge open".into()), Piece::End(Stop::Done)]
            } else {
                self.0.lock().unwrap().push(wire.clone());
                if messages == 1 {
                    if std::env::var_os(CRASH).is_some() {
                        let end = *wire.ends.last().unwrap();
                        fs::write("front", &wire.plain[..end]).unwrap();
                    }
                    vec![
                        Piece::Block(Block::Call {
                            id: "survey".into(),
                            item_id: None,
                            tool: "delegate".into(),
                            args: Json(
                                r#"{"name":"east","task":"inspect","folder":"east","tools":[]}"#
                                    .into(),
                            ),
                        }),
                        Piece::End(Stop::Calls),
                    ]
                } else {
                    vec![Piece::Text("finished".into()), Piece::End(Stop::Done)]
                }
            };
            Ok(Box::new(Reply(pieces.into_iter())) as Box<dyn Answering>)
        })
    }
}

fn parent() -> SessionKey {
    SessionKey {
        owner: Owner::new("atlas", "reader", "guide").unwrap(),
        name: "parent".into(),
    }
}
fn opening(dir: &Path) -> Opening {
    Opening {
        affinity: parent(),
        format: Format::Messages,
        model: "local".into(),
        effort: "low".into(),
        thinking: None,
        max_output: 128,
        lane: Lane("survey".into()),
        fixed: "Survey routes.".into(),
        tail: String::new(),
        shape: None,
        parent: None,
        tools: vec![psys_runtime::delegate_tool()],
        grant: ChildGrant {
            folder: dir.canonicalize().unwrap().to_str().unwrap().into(),
            tools: vec!["delegate".into()],
            limits: Limits {
                turns: 6,
                retries: 1,
                deaths: 4,
                all_deaths: 5,
                ms: 30000,
            },
        },
    }
}

async fn items(dir: &Path, key: SessionKey) -> Vec<Item> {
    let file = FileStore::open(dir.join(&key.name)).unwrap();
    Session::open(key, RunId(1), &Gate::new(Box::new(Policy)), file)
        .await
        .unwrap()
        .items()
        .unwrap()
        .to_vec()
}

async fn drive(dir: &Path, resume: bool) {
    let model = Arc::new(Script::default());
    let root = dir.to_owned();
    let parts = Parts::new(model.clone(), Gate::new(Box::new(Policy)), move |key| {
        FileStore::open(root.join(&key.name))
            .map(|file| Disk(file, key != &parent()))
            .map_err(|e| StoreError::Unsure(e.to_string()))
    });
    let app = Icarus::new(parts);
    let live = app
        .open(
            parent(),
            opening(dir),
            How::Either,
            (!resume).then(|| ("review".into(), Delivery::Immediate)),
        )
        .await
        .unwrap();
    let mut events = live.events();
    timeout(Duration::from_secs(5), async {
        loop {
            match events.recv().await.unwrap().kind {
                EventKind::Ended { answer, .. } => {
                    assert_eq!(answer.as_deref(), Some("finished"));
                    break;
                }
                EventKind::Failure(e) => panic!("{e}"),
                _ => {}
            }
        }
    })
    .await
    .unwrap();
    live.close().await.unwrap();
    let log = items(dir, parent()).await;
    let starts: Vec<_> = log
        .iter()
        .filter_map(|i| {
            if let Entry::ChildStarted(s) = &i.event {
                Some(s)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(starts.len(), 1);
    let start = starts[0];
    assert!(start.grant.is_subset_of(&opening(dir).grant));
    assert!(start.grant.tools.is_empty());
    assert_eq!(
        Path::new(&start.grant.folder),
        dir.join("east").canonicalize().unwrap()
    );
    assert_eq!(start.child.owner, parent().owner);
    let child = items(dir, start.child.clone()).await;
    assert!(
        matches!(&child[0].event,Entry::Opened(o) if o.parent==Some(start.first(&parent())) && o.tools.is_empty())
    );
    assert_eq!(
        child
            .iter()
            .filter(|i| matches!(i.event, Entry::Words(_)))
            .count(),
        1
    );
    assert_eq!(
        child
            .iter()
            .filter(|i| matches!(i.event, Entry::Ended { .. }))
            .count(),
        1
    );
    let ends: Vec<_> = log
        .iter()
        .filter_map(|i| {
            if let Entry::ChildSettled(c) = &i.event {
                Some(c)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(ends.len(), 1);
    assert_eq!(ends[0].how, ChildHow::Done);
    assert_eq!(ends[0].result, "bridge open");
    let wires = model.0.lock().unwrap();
    if resume {
        let front = fs::read(dir.join("front")).unwrap();
        assert!(!front.is_empty());
        assert_eq!(wires.len(), 1);
        assert!(wires[0].ends.contains(&front.len()));
        assert!(wires[0].plain.starts_with(&front));
    } else {
        assert_eq!(wires.len(), 2);
        assert!(wires[0].is_continued_by(&wires[1]));
    }
    assert_eq!(
        std::str::from_utf8(&wires.last().unwrap().bytes)
            .unwrap()
            .matches("bridge open")
            .count(),
        1
    );
}

#[tokio::test]
async fn settles_once_and_preserves_the_front() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("east")).unwrap();
    drive(dir.path(), false).await;
}

struct AskParent;
impl Rules for AskParent {
    fn may(&self, key: &SessionKey, call: &Call, approved: bool) -> Option<bool> {
        assert_eq!(key, &parent());
        assert_eq!(call.act.kind, Kind::Child);
        approved.then_some(true)
    }
}

#[tokio::test]
async fn only_an_approved_parent_call_can_open_a_child() {
    use psys_runtime::{Decision, Status};
    for decision in [Decision::No, Decision::Yes] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_owned();
        fs::create_dir(root.join("east")).unwrap();
        let opened = Arc::new(Mutex::new(Vec::new()));
        let trace = opened.clone();
        let parts = Parts::new(
            Arc::new(Script::default()),
            Gate::new(Box::new(AskParent)),
            move |key| {
                if key != &parent() {
                    trace.lock().unwrap().push(key.clone());
                }
                FileStore::open(root.join(&key.name)).map_err(|e| StoreError::Unsure(e.to_string()))
            },
        );
        let live = Icarus::new(parts)
            .open(
                parent(),
                opening(dir.path()),
                How::Create,
                Some(("review".into(), Delivery::Immediate)),
            )
            .await
            .unwrap();
        let mut events = live.events();
        let mut answered = false;
        timeout(Duration::from_secs(5), async {
            loop {
                match events.recv().await.unwrap().kind {
                    EventKind::Question { id, call, .. } => {
                        assert!(!answered);
                        assert_eq!(call.act.kind, Kind::Child);
                        assert!(opened.lock().unwrap().is_empty());
                        assert_eq!(live.answer(id, decision).await.unwrap(), Status::Taken);
                        answered = true;
                    }
                    EventKind::Ended { .. } => break,
                    EventKind::Failure(e) => panic!("{e}"),
                    _ => {}
                }
            }
        })
        .await
        .unwrap();
        live.close().await.unwrap();
        assert!(answered);
        assert_eq!(
            opened.lock().unwrap().len(),
            usize::from(decision == Decision::Yes)
        );
    }
}

#[tokio::test]
async fn process_death_reopens_the_recorded_child() {
    if std::env::var_os(CRASH).is_some() {
        drive(&std::env::current_dir().unwrap(), false).await;
        panic!("missed crash point");
    }
    for point in [
        "allowed",
        "child_started",
        "opened",
        "answer",
        "ended",
        "child_settled",
    ] {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("east")).unwrap();
        let mut process = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "process_death_reopens_the_recorded_child"])
            .env(CRASH, point)
            .current_dir(dir.path())
            .spawn()
            .unwrap();
        let marker = dir.path().join("synced");
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !marker.exists() && std::time::Instant::now() < deadline {
            assert_eq!(process.try_wait().unwrap(), None, "missed {point}");
            std::thread::sleep(Duration::from_millis(5));
        }
        process.kill().unwrap();
        assert!(!process.wait().unwrap().success());
        assert_eq!(fs::read_to_string(marker).unwrap(), point);
        drive(dir.path(), true).await;
    }
}
