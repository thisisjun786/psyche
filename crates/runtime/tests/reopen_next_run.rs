// SPDX-License-Identifier: AGPL-3.0-only
use psyche_outlets::wire::{affinity, wire};
use psyche_outlets::{
    BoxFuture, Store,
    model::{Answering, Model},
    store::{Opened, StoreError, Writer},
};
use psyche_permission::{Gate, Rules};
use psyche_record::{FileStore, Session};
use psyche_runtime::{EventKind, Events, How, Icarus, Parts};
use psyche_types::*;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering::SeqCst},
};
use tokio::time::{Duration, timeout};

struct Allow;
impl Rules for Allow {
    fn may(&self, _: &SessionKey, _: &Call, _: bool) -> Option<bool> {
        Some(true)
    }
}

#[derive(Clone)]
struct CountingFile {
    inner: Arc<FileStore>,
    opens: Arc<AtomicUsize>,
}

impl Store for CountingFile {
    fn open<'a>(&'a self, key: SessionKey) -> BoxFuture<'a, Result<Opened, StoreError>> {
        self.opens.fetch_add(1, SeqCst);
        self.inner.open(key)
    }
    fn append<'a>(
        &'a self,
        writer: &'a mut Writer,
        after: u64,
        lines: &'a [Json],
    ) -> BoxFuture<'a, Result<u64, StoreError>> {
        self.inner.append(writer, after, lines)
    }
}

struct Pieces(std::vec::IntoIter<Piece>);
impl Answering for Pieces {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async { self.0.next().map(Ok) })
    }
}

struct Script {
    format: Format,
    reply: &'static str,
    sent: Mutex<Vec<Wire>>,
}

impl Model for Script {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        wire(request, self.format, &affinity(request, b"reopen-next-run"))
    }
    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        let bytes = wire.clone();
        Box::pin(async move {
            self.sent.lock().unwrap().push(bytes);
            let out = vec![
                Piece::Text(self.reply.into()),
                Piece::Block(Block::Text(self.reply.into())),
                Piece::End(Stop::Done),
            ];
            Ok(Box::new(Pieces(out.into_iter())) as Box<dyn Answering + 'a>)
        })
    }
}

async fn wait_ended(events: &mut Events) {
    timeout(Duration::from_secs(5), async {
        loop {
            match events.recv().await {
                Some(ev) if matches!(ev.kind, EventKind::Ended { .. }) => return,
                Some(ev) => {
                    if let EventKind::Failure(f) = &ev.kind {
                        panic!("unexpected failure: {f}");
                    }
                }
                None => panic!("events closed before Ended"),
            }
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn reopening_ended_conversation_reuses_validated_session() {
    for format in [Format::Messages, Format::Responses] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        let key = SessionKey {
            owner: Owner::new("app", "person", "agent").unwrap(),
            name: "s0".into(),
        };
        let opening = Opening {
            affinity: key.clone(),
            format,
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
                folder: dir.path().display().to_string(),
                tools: vec![],
                limits: Limits {
                    turns: 10,
                    retries: 1,
                    deaths: 3,
                    all_deaths: 10,
                    ms: 60_000,
                },
            },
            parent: None,
        };

        {
            let store = CountingFile {
                inner: Arc::new(FileStore::open(&path).unwrap()),
                opens: Arc::new(AtomicUsize::new(0)),
            };
            let model1 = Arc::new(Script {
                format,
                reply: "first-reply",
                sent: Mutex::new(Vec::new()),
            });
            let parts1 = Parts::new(model1, Gate::new(Box::new(Allow)), {
                let store = store.clone();
                move |_| Ok(store.clone())
            });
            let live1 = Icarus::new(parts1)
                .open(
                    key.clone(),
                    opening.clone(),
                    How::Create,
                    Some(("first-user".into(), Delivery::Immediate)),
                )
                .await
                .unwrap();
            let mut events1 = live1.events();
            wait_ended(&mut events1).await;
            drop(events1);
            live1.close().await.unwrap();
        }

        {
            let store2 = CountingFile {
                inner: Arc::new(FileStore::open(&path).unwrap()),
                opens: Arc::new(AtomicUsize::new(0)),
            };
            let model2 = Arc::new(Script {
                format,
                reply: "second-reply",
                sent: Mutex::new(Vec::new()),
            });
            let parts2 = Parts::new(model2.clone(), Gate::new(Box::new(Allow)), {
                let store = store2.clone();
                move |_| Ok(store.clone())
            });
            let live2 = Icarus::new(parts2)
                .open(
                    key.clone(),
                    opening,
                    How::Resume,
                    Some(("second-user".into(), Delivery::Immediate)),
                )
                .await
                .unwrap();
            let mut events2 = live2.events();
            wait_ended(&mut events2).await;
            drop(events2);
            live2.close().await.unwrap();

            assert_eq!(
                store2.opens.load(SeqCst),
                1,
                "reopening an ended {format:?} session must call Store::open once"
            );
            let sent = model2.sent.lock().unwrap();
            assert_eq!(sent.len(), 1);
            let body = String::from_utf8_lossy(&sent[0].bytes);
            assert!(body.contains("first-reply"));
            assert!(body.contains("second-user"));
        }

        let session = Session::open(
            key,
            RunId(2),
            &Gate::new(Box::new(Allow)),
            FileStore::open(&path).unwrap(),
        )
        .await
        .unwrap();
        let items = session.items().unwrap();
        assert!(items.iter().any(|i| i.run == RunId(1)));
        assert!(items.iter().any(|i| i.run == RunId(2)));
    }
}
