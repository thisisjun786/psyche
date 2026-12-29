// SPDX-License-Identifier: AGPL-3.0-only
use psyche_outlets::wire::{wire, wire_after};
use psyche_outlets::{
    BoxFuture,
    model::{Answering, Model},
    past::{Past, What},
    store::StoreError,
};
use psyche_permission::{Gate, Rules};
use psyche_record::{FileStore, Session, Sessions};
use psyche_runtime::{
    EventKind, Events, How, Icarus, Live, Parts, drive::seat::FileSeat, host::history,
};
use psyche_types::*;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

const KEEP: &str = "keep-green-fern";
const OLD: &str = "withdraw-blue-orchid";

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

struct Script {
    format: Format,
    sent: Mutex<Vec<Wire>>,
}
impl Model for Script {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        wire(request, self.format, "stable")
    }

    fn wire_after(&self, request: &Request, prior: Option<&Receipt>) -> Result<Wire, ModelError> {
        wire_after(request, self.format, "stable", prior)
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async move {
            self.sent.lock().unwrap().push(wire.clone());
            let answer = if body(wire).contains("resume probe") {
                "resumed"
            } else {
                "done"
            };
            let pieces = [Piece::Text(answer.into()), Piece::End(Stop::Done)];
            let reply: Box<dyn Answering> = Box::new(Reply(pieces.into_iter()));
            Ok(reply)
        })
    }
}

async fn open(root: &Path, key: &SessionKey, how: How, script: &Arc<Script>) -> Live {
    let db = Sessions::at(root.join("sessions"));
    let mut parts = Parts::new(script.clone(), Gate::new(Box::new(Deny)), move |k| {
        match how {
            How::Create => db.create(k),
            How::Resume => db.resume(k),
            How::Either => unreachable!(),
        }
        .map_err(|e| StoreError::Unsure(e.to_string()))
    });
    parts.seat = Some(Arc::new(FileSeat::open(root.join("seat")).unwrap()));
    let opening = Opening {
        affinity: key.clone(),
        format: script.format,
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
    Icarus::new(parts)
        .open(key.clone(), opening, how, None)
        .await
        .unwrap()
}

async fn turn(live: &Live, events: &mut Events, words: &str) -> Option<Reset> {
    live.say(words, Delivery::Immediate).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        let mut used = Vec::new();
        loop {
            match events.recv().await.unwrap().kind {
                EventKind::Used(r) => used.push(r.reset),
                EventKind::Ended { answer, .. } => {
                    assert_eq!(answer.as_deref(), Some("done"));
                    assert_eq!(used.len(), 1);
                    return used[0];
                }
                EventKind::Failure(error) => panic!("{error}"),
                _ => {}
            }
        }
    })
    .await
    .unwrap()
}

fn body(wire: &Wire) -> &str {
    std::str::from_utf8(&wire.bytes).unwrap()
}

fn journal(root: &Path, exclude: Option<&Path>) -> PathBuf {
    let owner = fs::read_dir(root.join("sessions"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    fs::read_dir(owner)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|p| p.extension().is_some_and(|e| e == "jsonl") && Some(p.as_path()) != exclude)
        .unwrap()
}

async fn replay_prefixes(root: &Path, key: &SessionKey, path: &Path, format: Format) {
    let gate = Gate::new(Box::new(Deny));
    let seat = FileSeat::open(root.join("seat")).unwrap();
    let journal = fs::read_to_string(path).unwrap();
    let mut prefix = String::new();
    let mut receipts = Vec::new();
    let mut previous = String::new();
    // A physical line commits the whole batch, including copied origins on a fork.
    for (n, batch) in journal.split_inclusive('\n').enumerate() {
        prefix.push_str(batch);
        let copy = root.join(format!("{}-{n}", key.name));
        fs::write(&copy, &prefix).unwrap();
        let file = FileStore::open(copy).unwrap();
        let mut session = Session::open(key.clone(), RunId(1), &gate, file)
            .await
            .unwrap();
        let items = session.items().unwrap();
        let Some(marker) = items
            .iter()
            .position(|i| matches!(i.event, Entry::Withdrawn { .. }))
        else {
            previous.clone_from(&prefix);
            continue;
        };
        if !previous.is_empty() {
            // The seat is durable, but the matching marker was lost.
            restart(root, key, path, format, &previous, n - 1).await;
            previous.clear();
        }
        restart(root, key, path, format, &prefix, n).await;
        receipts = items[marker..]
            .iter()
            .filter_map(|i| match &i.event {
                Entry::Used(r) => Some(r.reset),
                _ => None,
            })
            .collect();
        let (actual, request, reset) = history::prepare(&mut session, Some(&seat), |_| async {
            panic!("unexpected compaction")
        })
        .await
        .unwrap();
        assert_eq!(actual, format);
        assert_eq!(reset, receipts.is_empty().then_some(Reset::Withdrawn));
        let rendered = wire(&request, format, "stable").unwrap();
        assert!(body(&rendered).contains(KEEP), "{path:?} batch {n}");
        assert!(body(&rendered).contains("[withdrawn by the user]"));
        assert!(!body(&rendered).contains(OLD), "{path:?} batch {n}");
    }
    assert_eq!(receipts, [Some(Reset::Withdrawn), None]);
}

async fn restart(
    root: &Path,
    key: &SessionKey,
    path: &Path,
    format: Format,
    prefix: &str,
    n: usize,
) {
    tokio::time::timeout(Duration::from_secs(5), async {
        let dir = tempfile::tempdir().unwrap();
        let copy = dir.path().join(path.strip_prefix(root).unwrap());
        fs::create_dir_all(copy.parent().unwrap()).unwrap();
        fs::write(&copy, prefix).unwrap();
        fs::copy(root.join("seat"), dir.path().join("seat")).unwrap();
        let script = Arc::new(Script {
            format,
            sent: Mutex::default(),
        });
        let live = open(dir.path(), key, How::Resume, &script).await;
        let mut events = live.events();
        live.say("resume probe", Delivery::Boundary).await.unwrap();
        loop {
            match events.recv().await.unwrap().kind {
                EventKind::Ended {
                    answer: Some(a), ..
                } if a == "resumed" => break,
                EventKind::Failure(e) => panic!("{format:?} batch {n}: {e}"),
                _ => {}
            }
        }
        live.close().await.unwrap();
        for request in script.sent.lock().unwrap().iter() {
            assert!(!body(request).contains(OLD));
            assert!(body(request).contains("[withdrawn by the user]"));
        }
        let gate = Gate::new(Box::new(Deny));
        let session = Session::open(key.clone(), RunId(1), &gate, FileStore::open(copy).unwrap())
            .await
            .unwrap();
        let items = session.items().unwrap();
        assert_eq!(
            items
                .iter()
                .filter(|i| matches!(&i.event, Entry::Used(r) if r.reset == Some(Reset::Withdrawn)))
                .count(),
            1,
            "{format:?} batch {n}"
        );
        assert_eq!(
            items
                .iter()
                .filter(|i| matches!(i.event, Entry::Withdrawn { .. }))
                .count(),
            1
        );
    })
    .await
    .unwrap_or_else(|_| panic!("{format:?} batch {n} stalled"));
}

#[tokio::test]
async fn withdrawn_words_stay_out_of_reopened_and_forked_requests() {
    for format in [Format::Messages, Format::Responses] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let db = Sessions::at(root.join("sessions"));
        let key = SessionKey {
            owner: Owner::new("app", "reader", "guide").unwrap(),
            name: "chat".into(),
        };
        let script = Arc::new(Script {
            format,
            sent: Mutex::default(),
        });
        let live = open(root, &key, How::Create, &script).await;
        let mut events = live.events();
        assert_eq!(turn(&live, &mut events, KEEP).await, None);
        assert_eq!(turn(&live, &mut events, OLD).await, None);
        let before = script.sent.lock().unwrap()[1].clone();
        assert!(body(&before).contains(OLD));
        let cut = db.entries(&key).unwrap().items.last().unwrap().seq;
        let mut source = None;
        for (id, _) in db.ended(&key.owner).await.unwrap() {
            let past = db.stretch(&key.owner, &id).await.unwrap().unwrap();
            for line in past.lines {
                if matches!(line.what, What::Said { text, .. } if text == OLD) {
                    source = Some(line.source);
                }
            }
        }
        let original = journal(root, None);
        let early = db.fork(&key, cut, "early").await.unwrap();
        let early_path = journal(root, Some(&original));
        for path in [&original, &early_path] {
            assert!(fs::read_to_string(path).unwrap().contains(OLD));
        }
        live.forget(source.unwrap()).await.unwrap();
        for path in [&original, &early_path] {
            let stored = fs::read_to_string(path).unwrap();
            assert!(
                !stored.contains(OLD),
                "retained withdrawn words in {path:?}"
            );
            assert!(stored.contains(KEEP));
        }
        assert!(!format!("{:?}", db.history(&early).unwrap()).contains(OLD));
        live.close().await.unwrap();

        // The cut predates the marker. The fork must still honor the original line ID.
        let fork = db.fork(&key, cut, "branch").await.unwrap();
        let branch = fs::read_dir(original.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|p| {
                p.extension().is_some_and(|e| e == "jsonl") && *p != original && *p != early_path
            })
            .unwrap();
        for (session, path) in [(&key, original), (&fork, branch), (&early, early_path)] {
            script.sent.lock().unwrap().clear();
            for (words, reset) in [("after", Some(Reset::Withdrawn)), ("later", None)] {
                let live = open(root, session, How::Resume, &script).await;
                assert_eq!(turn(&live, &mut live.events(), words).await, reset);
                live.close().await.unwrap();
            }
            let sent = script.sent.lock().unwrap().clone();
            assert_eq!(sent.len(), 2);
            for request in &sent {
                assert!(body(request).contains(KEEP));
                assert!(body(request).contains("after"));
                assert!(!body(request).contains(OLD));
            }
            assert!(body(&sent[1]).contains("later"));
            assert!(!before.is_continued_by(&sent[0]));
            assert!(sent[0].is_continued_by(&sent[1]));
            assert!(sent[1].ends.len() > sent[0].ends.len());
            replay_prefixes(root, session, &path, format).await;
        }
    }
}
