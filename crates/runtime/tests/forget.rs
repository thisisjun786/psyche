// SPDX-License-Identifier: AGPL-3.0-only
// allow: SIZE_OK — one crash scenario runs both sides of the same test executable.
mod common;

use psys_outlets::{
    BoxFuture, Store,
    commit::{Claim, Claimed, Commit, RecordReader},
    model::{Answering, Model},
    past::{Past, What},
    store::{Opened, StoreError, Writer},
};
use psys_permission::{Gate, Rules};
use psys_runtime::{EventKind, How, Icarus, Live, Parts, drive::seat::FileSeat, host::history};
use psys_session_journal::{Session, SessionStore, Sessions};
use psys_types::*;
use std::{
    env,
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Command, Stdio},
    sync::{Arc, OnceLock, mpsc},
    time::Duration,
};

const CHILD: &str = "PSYCHE_FORGET_ROOT";
const READY: &str = "forget reached journal append";
const OLD: &str = "withdrawn-blue-orchid";
const LIMIT: Duration = Duration::from_secs(15);

struct Interrupt {
    store: SessionStore,
    armed: Arc<OnceLock<()>>,
}

impl Store for Interrupt {
    fn open(&self, key: SessionKey) -> BoxFuture<'_, Result<Opened, StoreError>> {
        self.store.open(key)
    }

    fn append<'a>(
        &'a self,
        writer: &'a mut Writer,
        after: u64,
        lines: &'a [Json],
    ) -> BoxFuture<'a, Result<u64, StoreError>> {
        if self.armed.get().is_some() {
            writeln!(std::io::stdout().lock(), "\n{READY}").unwrap();
            return Box::pin(std::future::pending());
        }
        self.store.append(writer, after, lines)
    }
}

fn kill_at_append(root: &Path, source: &SourceRef) {
    let mut child = Command::new(env::current_exe().unwrap())
        .args(["--exact", "forget_survives_kill_before_append"])
        .arg("--nocapture")
        .env(CHILD, root)
        .env("PSYCHE_FORGET_SOURCE", &source.id)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let pipe = child.stdout.take().unwrap();
    std::thread::scope(|scope| {
        let (tx, rx) = mpsc::sync_channel(1);
        scope.spawn(move || {
            for line in BufReader::new(pipe).lines() {
                if line.unwrap() == READY {
                    tx.send(()).unwrap();
                    break;
                }
            }
        });
        let reached = rx.recv_timeout(LIMIT);
        child.kill().unwrap();
        let status = child.wait().unwrap();
        reached.expect("child never reached the forget append");
        #[cfg(unix)]
        assert_eq!(
            std::os::unix::process::ExitStatusExt::signal(&status),
            Some(9)
        );
        assert!(!status.success());
    });
}

struct Deny;
impl Rules for Deny {
    fn may(&self, _: &SessionKey, _: &Call, _: bool) -> Option<bool> {
        Some(false)
    }
}

struct Reply(std::array::IntoIter<Piece, 2>);
impl Answering for Reply {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async { self.0.next().map(Ok) })
    }
}

struct Witness(How);
impl Model for Witness {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        common::render(request)
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async move {
            let body = std::str::from_utf8(&wire.bytes).unwrap();
            assert_eq!(body.contains(OLD), self.0 == How::Create);
            if self.0 == How::Resume {
                assert_eq!(common::input(wire), "first");
                assert!(body.contains("followup"));
            }
            let pieces = [Piece::Text("done".into()), Piece::End(Stop::Done)];
            let reply: Box<dyn Answering> = Box::new(Reply(pieces.into_iter()));
            Ok(reply)
        })
    }
}

fn key() -> SessionKey {
    SessionKey {
        owner: Owner::new("app", "reader", "guide").unwrap(),
        name: "chat".into(),
    }
}

async fn open(root: &Path, how: How, armed: Arc<OnceLock<()>>) -> Live {
    let db = Sessions::at(root);
    let gate = Gate::new(Box::new(Deny));
    let mut parts = Parts::new(Arc::new(Witness(how)), gate, move |k| {
        let store = match how {
            How::Create => db.create(k),
            How::Resume => db.resume(k),
            How::Either => unreachable!(),
        }
        .map_err(|e| StoreError::Unsure(e.to_string()))?;
        Ok(Interrupt {
            store,
            armed: Arc::clone(&armed),
        })
    });
    parts.seat = Some(Arc::new(FileSeat::open(root.join("seat")).unwrap()));
    let opening = Opening {
        affinity: key(),
        format: Format::Messages,
        model: "script".into(),
        effort: "low".into(),
        thinking: None,
        max_output: 64,
        lane: Lane("chat".into()),
        fixed: "Answer briefly.".into(),
        tail: String::new(),
        tools: vec![],
        shape: None,
        grant: ChildGrant {
            folder: ".".into(),
            tools: vec![],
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
    let app = Icarus::new(parts);
    app.open(key(), opening, how, None).await.unwrap()
}

async fn turn(live: &Live, words: &str) {
    let mut events = live.events();
    live.say(words, Delivery::Immediate).await.unwrap();
    loop {
        match events.recv().await.unwrap().kind {
            EventKind::Ended { answer, .. } => {
                assert_eq!(answer.as_deref(), Some("done"));
                return;
            }
            EventKind::Failure(error) => panic!("{error}"),
            _ => {}
        }
    }
}

fn step(key_name: &str, basis: &[SourceRef]) -> Step {
    Step {
        engine: "proof".into(),
        owner: key().owner,
        key: StepKey(key_name.into()),
        basis: basis.to_vec(),
        seen: None,
    }
}

async fn claim(seat: &FileSeat, step: Step) -> Claim {
    let Claimed::Yours(c) = seat.claim(step, At(0), 10, 1).await.unwrap() else {
        panic!("expected a live claim");
    };
    c
}

fn proposal(made_from: &[SourceRef]) -> Proposal {
    Proposal {
        kind: "note".into(),
        at: At(0),
        body: Json("{}".into()),
        made_from: made_from.to_vec(),
    }
}

async fn journal(db: &Sessions) -> Vec<Item> {
    let gate = Gate::new(Box::new(Deny));
    let file = db.resume(&key()).unwrap();
    let session = Session::open(key(), RunId(1), &gate, file).await.unwrap();
    session.items().unwrap().to_vec()
}

#[tokio::test]
async fn forget_survives_kill_before_append() {
    if let Some(root) = env::var_os(CHILD) {
        let armed = Arc::new(OnceLock::new());
        let live = open(Path::new(&root), How::Create, Arc::clone(&armed)).await;
        let source = SourceRef {
            id: env::var("PSYCHE_FORGET_SOURCE").unwrap(),
            revision: 1,
        };
        let note = Note {
            text: OLD.into(),
            from: vec![source.clone()],
            seen: Seen::Everyone,
        };
        live.add_note("recall".into(), note).await.unwrap();
        turn(&live, "first").await;
        armed.set(()).unwrap();
        let result = live.forget(source).await;
        panic!("forget returned before kill: {result:?}");
    }

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let seat = FileSeat::open(root.join("seat")).unwrap();
    seat.start("proof").await.unwrap();
    let original = claim(&seat, step("original", &[])).await;
    let Committed::Written(seqs) = seat.commit(original, vec![proposal(&[])]).await.unwrap() else {
        panic!("source record missing");
    };
    let [seq] = seqs.as_slice() else {
        panic!("expected one source record")
    };
    let id = format!("record:{seq}");
    let source = SourceRef { id, revision: 1 };
    let basis = std::slice::from_ref(&source);
    let derived = claim(&seat, step("derived", basis)).await;
    let written = seat.commit(derived, vec![proposal(basis)]).await.unwrap();
    assert_eq!(written, Committed::Written(vec![2]));
    let owner = &key().owner;
    assert_eq!(seat.read("proof", owner, 0, 3).await.unwrap().len(), 2);
    let pending = claim(&seat, step("pending", basis)).await;
    drop(seat);

    kill_at_append(root, &source);

    let db = Sessions::at(root);
    let items = journal(&db).await;
    let marker = |i: &Item| matches!(&i.event, Entry::Withdrawn { source: s } if s == &source);
    assert!(
        !items
            .iter()
            .any(|i| matches!(i.event, Entry::Withdrawn { .. }))
    );
    assert!(items.iter().any(|i| {
        matches!(&i.event, Entry::Note(_, n) if n.text == OLD && n.from == basis && n.seen == Seen::Everyone)
    }));
    let seat = FileSeat::open(root.join("seat")).unwrap();
    assert_eq!(seat.fallen(basis).await.unwrap(), basis);
    let shown = history::visible(&items, Some(&seat)).await.unwrap();
    assert_eq!(shown.len(), 2);
    assert!(matches!(&shown[0].event, Entry::Words(w) if w.text == "first"));
    assert!(matches!(shown[1].event, Entry::Answer { .. }));
    assert!(seat.read("proof", owner, 0, 3).await.unwrap().is_empty());
    let late = seat.commit(pending, vec![proposal(&[])]).await.unwrap();
    assert_eq!(late, Committed::Refused(Refusal::Withdrawn));
    let fresh = step("fresh", basis);
    assert_eq!(
        seat.claim(fresh, At(1), 10, 1).await.unwrap(),
        Claimed::No(Refusal::Withdrawn)
    );

    let live = open(root, How::Resume, Arc::default()).await;
    let stored = std::fs::read_dir(root)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|p| p.is_dir())
        .unwrap();
    let file = std::fs::read_dir(stored)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|p| p.extension().is_some_and(|e| e == "jsonl"))
        .unwrap();
    assert!(!std::fs::read_to_string(file).unwrap().contains(OLD));
    let history = db.history(&key()).unwrap();
    assert_eq!(history.len(), 2);
    assert!(history.iter().all(|i| !matches!(i.event, Entry::Note(..))));
    let ended = db.ended(owner).await.unwrap();
    assert_eq!(ended.len(), 1);
    let past = db.stretch(owner, &ended[0].0).await.unwrap().unwrap();
    assert!(
        past.lines
            .iter()
            .all(|l| !matches!(l.what, What::Noted { .. }))
    );
    tokio::time::timeout(LIMIT, turn(&live, "followup"))
        .await
        .unwrap();
    live.forget(source.clone()).await.unwrap();
    live.forget(source.clone()).await.unwrap();
    live.close().await.unwrap();
    let items = journal(&db).await;
    assert_eq!(items.iter().filter(|i| marker(i)).count(), 1);
    let ended = db.ended(owner).await.unwrap();
    assert_eq!(ended.len(), 2);
    for (id, _) in ended {
        let past = db.stretch(owner, &id).await.unwrap().unwrap();
        assert!(
            past.lines
                .iter()
                .all(|l| !matches!(l.what, What::Noted { .. }))
        );
    }
}
