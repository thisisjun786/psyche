// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psyche_outlets::wire::{affinity, wire};
use psyche_runtime::Error;

struct SafeCall {
    format: Format,
    sends: AtomicUsize,
}

impl Model for SafeCall {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        wire(request, self.format, &affinity(request, b"runtime-tests"))
    }

    fn send<'a>(
        &'a self,
        _: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        self.sends.fetch_add(1, SeqCst);
        let pieces = [
            Piece::Block(Block::Call {
                item_id: (self.format == Format::Responses).then(|| "fc_1".into()),
                id: "call_1".into(),
                tool: "read".into(),
                args: Json(ARGS.into()),
            }),
            Piece::End(Stop::Calls),
        ];
        Box::pin(async move { Ok(Box::new(Pieces(pieces.into_iter())) as Box<dyn Answering>) })
    }
}

struct FailAnswer {
    file: FileStore,
    error: StoreError,
    failures: Arc<AtomicUsize>,
}

impl Store for FailAnswer {
    fn open(&self, key: SessionKey) -> BoxFuture<'_, Result<Opened, StoreError>> {
        self.file.open(key)
    }

    fn append<'a>(
        &'a self,
        writer: &'a mut Writer,
        after: u64,
        lines: &'a [Json],
    ) -> BoxFuture<'a, Result<u64, StoreError>> {
        assert_eq!(self.failures.load(SeqCst), 0, "append after store failure");
        if lines.iter().any(|line| {
            let item: serde_json::Value = serde_json::from_str(&line.0).unwrap();
            item["item"]["kind"] == "answer"
        }) {
            self.failures.fetch_add(1, SeqCst);
            return Box::pin(async { Err(self.error.clone()) });
        }
        self.file.append(writer, after, lines)
    }
}

async fn failed_answer(format: Format, error: StoreError) {
    let dir = tempfile::tempdir().unwrap();
    let journal = dir.path().join("chat");
    let model = Arc::new(SafeCall {
        format,
        sends: AtomicUsize::new(0),
    });
    let counts = Arc::new(Counts::default());
    let failures = Arc::new(AtomicUsize::new(0));
    let store = {
        let path = journal.clone();
        let failures = failures.clone();
        let error = error.clone();
        move |_: &SessionKey| {
            Ok(FailAnswer {
                file: FileStore::open(&path).map_err(|e| StoreError::Unsure(e.to_string()))?,
                error: error.clone(),
                failures: failures.clone(),
            })
        }
    };
    let mut parts = Parts::new(
        model.clone(),
        Gate::new(Box::new(Policy { ask: false })),
        store,
    );
    parts.hidden.push("private-marker".into());
    parts.classify = |_| Kind::Read;
    parts.hands = Some(Arc::new(Hands {
        journal,
        counts: counts.clone(),
    }));
    let mut settings = opening("read");
    settings.format = format;
    let first = Some(("go".into(), Delivery::Immediate));
    let live = Icarus::new(parts)
        .open(key(), settings, How::Create, first)
        .await
        .unwrap();
    let mut events = live.events();
    let expected = Error::Store(error);
    let failure = events.recv().await.expect("missing storage failure");
    assert_eq!(
        failure.kind,
        EventKind::Failure(psyche_runtime::Module::Mnemosyne.cause().into())
    );
    assert_eq!(failure.seq, None);
    assert_eq!(events.recv().await, None);
    assert_eq!(live.close().await, Err(expected));
    assert_eq!(failures.load(SeqCst), 1);
    assert_eq!(model.sends.load(SeqCst), 1);
    assert_eq!(counts.launches.load(SeqCst), 0);
    assert_eq!(counts.releases.load(SeqCst), 0);
}

#[tokio::test]
async fn opening_errors_keep_the_cause_and_mask_private_text() {
    let mut parts = Parts::new(
        Arc::new(SafeCall {
            format: Format::Messages,
            sends: AtomicUsize::new(0),
        }),
        Gate::new(Box::new(Policy { ask: false })),
        |_| Err::<FileStore, _>(StoreError::Unsure("disk full near VQKPZ\t NRYHW".into())),
    );
    parts.hidden.push("VQKPZ NRYHW".into());
    let err = Icarus::new(parts)
        .open(key(), opening("read"), How::Resume, None)
        .await
        .err()
        .expect("store factory must fail");
    let text = err.to_string();
    assert!(text.contains("disk full"));
    assert!(!text.contains("VQKPZ") && !text.contains("NRYHW"));
    assert!(!text.contains("Unsure("));
}

#[test]
fn display_explains_where_the_journal_is_damaged() {
    let text = Error::Store(StoreError::Damaged { seq: 37 }).to_string();
    assert_eq!(text, "The session journal is damaged at entry 37.");
    assert_eq!(
        Error::Failure("The disk is full.".into()).to_string(),
        "The disk is full."
    );
}

#[tokio::test]
async fn damaged_answer_append_stops_the_live_session() {
    for format in [Format::Messages, Format::Responses] {
        timeout(
            Duration::from_secs(5),
            failed_answer(format, StoreError::Damaged { seq: 17 }),
        )
        .await
        .expect("damaged answer append stalled");
    }
}

#[tokio::test]
async fn unsure_answer_append_stops_the_live_session() {
    for format in [Format::Messages, Format::Responses] {
        timeout(
            Duration::from_secs(5),
            failed_answer(format, StoreError::Unsure("sync failed".into())),
        )
        .await
        .expect("unsure answer append stalled");
    }
}

struct LostResult {
    file: FileStore,
    saved: bool,
}

impl Store for LostResult {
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
            if lines.iter().any(|line| {
                let row: serde_json::Value = serde_json::from_str(&line.0).unwrap();
                row["item"]["kind"] == "tool_result"
            }) {
                if self.saved {
                    self.file.append(writer, after, lines).await?;
                }
                return Err(StoreError::Unsure("lost reply".into()));
            }
            self.file.append(writer, after, lines).await
        })
    }
}

#[tokio::test]
async fn lost_result_stops_the_batch_and_reopening_checks_what_was_saved() {
    use interruptions::{scenarios::scenario, settings};
    const TOOLS: &[&str] = &["send", "notify"];
    for saved in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chat");
        let (original, counts) = scenario(&path, &[TOOLS], false);
        let journal = path.clone();
        let mut parts = Parts::new(original.model, original.gate, move |_| {
            Ok(LostResult {
                file: FileStore::open(&journal).map_err(|e| StoreError::Unsure(e.to_string()))?,
                saved,
            })
        });
        parts.hands = original.hands;
        let live = Icarus::new(parts)
            .open(
                key(),
                settings(TOOLS),
                How::Create,
                Some(("go".into(), Delivery::Immediate)),
            )
            .await
            .unwrap();
        let mut events = live.events();
        while !matches!(next_action(&mut events).await, EventKind::Failure(_)) {}
        assert_eq!(
            live.close().await,
            Err(Error::Store(StoreError::Unsure("lost reply".into())))
        );
        assert_eq!(*counts.ledger.lock().unwrap(), ["send"]);

        let (parts, counts) = scenario(&path, &[], false);
        let live = Icarus::new(parts)
            .open(key(), settings(TOOLS), How::Resume, None)
            .await
            .unwrap();
        let mut events = live.events_after(0);
        let mut outcomes = vec![];
        loop {
            match next_action(&mut events).await {
                EventKind::ToolEnded { how, .. } => outcomes.push(how),
                EventKind::Question {
                    id,
                    call,
                    reason: Reason::Permission,
                    ..
                } => {
                    assert_eq!(call.tool, "notify");
                    assert_eq!(live.answer(id, Decision::No).await, Ok(Status::Taken));
                }
                EventKind::Ended { .. } => break,
                EventKind::Failure(e) => panic!("{e}"),
                _ => {}
            }
        }
        live.close().await.unwrap();
        assert_eq!(counts.checks.load(SeqCst), usize::from(!saved));
        assert_eq!(counts.releases.load(SeqCst), 0);
        assert_eq!(
            outcomes,
            [
                if saved {
                    Outcome::Done
                } else {
                    Outcome::Unknown
                },
                Outcome::Blocked
            ]
        );
    }
}
