// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use std::sync::Mutex;

const WORDS: &str = "change destination";

struct Arrival {
    file: FileStore,
    counts: Arc<Counts>,
    finished: Arc<Notify>,
}

impl Store for Arrival {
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
            let seq = self.file.append(writer, after, lines).await?;
            if lines
                .iter()
                .any(|line| line.0.contains(r#""kind":"words""#) && line.0.contains(WORDS))
            {
                // The driver has selected Said and cannot signal Cut until we return.
                self.counts.last_finished.notify_one();
                self.finished.notified().await;
            }
            Ok(seq)
        })
    }
}

#[derive(Clone)]
struct SendOnce {
    counts: Arc<Counts>,
    finished: Arc<Notify>,
    result: ActResult,
}

impl Tools for SendOnce {
    fn launch(&self, begun: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>> {
        assert_eq!(begun.call().act.kind, Kind::Outward);
        assert_eq!(self.counts.launches.fetch_add(1, SeqCst), 0);
        Box::pin(async move { Ok(Box::new(self.clone()) as Box<dyn Pending>) })
    }

    fn reopen<'a>(&'a self, _: &'a Identity) -> BoxFuture<'a, Reopened> {
        Box::pin(async { Reopened::Gone })
    }

    fn check<'a>(&'a self, _: Gone<'a>) -> BoxFuture<'a, Effect> {
        self.counts.checks.fetch_add(1, SeqCst);
        Box::pin(async { Effect::Unknown })
    }
}

impl Pending for SendOnce {
    fn identity(&self) -> Identity {
        IDENTITY
    }

    fn release(self: Box<Self>, permit: Release<'_>) -> Option<Box<dyn Running>> {
        assert_eq!(permit.receipt().identity, IDENTITY);
        self.counts.releases.fetch_add(1, SeqCst);
        Some(self)
    }
}

impl Running for SendOnce {
    fn finish(&mut self) -> BoxFuture<'_, ActResult> {
        Box::pin(async move {
            self.counts.first_started.notify_one();
            self.counts.last_finished.notified().await;
            // On the current-thread runtime this poll returns before append resumes.
            self.finished.notify_one();
            self.result.clone()
        })
    }

    fn stop(self: Box<Self>) -> BoxFuture<'static, Stopped> {
        panic!("cut reached the worker before finish returned")
    }
}

struct Conversation {
    format: Format,
    requests: Mutex<Vec<Wire>>,
}

struct AskOnRepeat;

impl Rules for AskOnRepeat {
    fn may(&self, _: &SessionKey, call: &Call, _: bool) -> Option<bool> {
        (call.act.id == 0).then_some(true)
    }
}

impl Model for Conversation {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        psyche_outlets::wire::wire(request, self.format, "stable")
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        let mut requests = self.requests.lock().unwrap();
        let body = std::str::from_utf8(&wire.bytes).unwrap();
        let pieces = if !body.contains("call_2") {
            let n = if body.contains("call_1") { 2 } else { 1 };
            [
                Piece::Block(Block::Call {
                    item_id: (self.format == Format::Responses).then(|| format!("fc_{n}")),
                    id: format!("call_{n}"),
                    tool: "send".into(),
                    args: Json(ARGS.into()),
                }),
                Piece::End(Stop::Calls),
            ]
        } else {
            [Piece::Text("finished".into()), Piece::End(Stop::Done)]
        };
        if !body.contains("call_2") {
            requests.push(wire.clone());
        }
        Box::pin(async move { Ok(Box::new(Pieces(pieces.into_iter())) as Box<dyn Answering>) })
    }
}

async fn run_cut(
    path: &Path,
    how: How,
    model: &Arc<Conversation>,
    worker: &Arc<SendOnce>,
) -> Vec<EventKind> {
    let journal = path.to_owned();
    let gate = worker.clone();
    let store = move |_: &SessionKey| {
        Ok(Arrival {
            file: FileStore::open(&journal).map_err(|e| StoreError::Unsure(e.to_string()))?,
            counts: gate.counts.clone(),
            finished: gate.finished.clone(),
        })
    };
    let mut parts = Parts::new(model.clone(), Gate::new(Box::new(AskOnRepeat)), store);
    parts.hands = Some(worker.clone());
    parts.hidden.push("violet meadow".into());
    let mut settings = opening("send");
    settings.format = model.format;
    let first = (how == How::Create).then(|| ("go".into(), Delivery::Immediate));
    let live = Icarus::new(parts)
        .open(key(), settings, how, first)
        .await
        .unwrap();
    if how == How::Create {
        worker.counts.first_started.notified().await;
        live.say(WORDS, Delivery::Immediate).await.unwrap();
    }
    let mut history = live.events_after(0);
    let mut results = Vec::new();
    let mut questions = Vec::new();
    loop {
        match history.recv().await.unwrap().kind {
            EventKind::Question {
                id,
                call_id,
                reason,
                ..
            } => {
                questions.push((call_id, reason));
                assert_eq!(live.answer(id, Decision::No).await, Ok(Status::Taken));
            }
            EventKind::QuestionClosed { yes: false, .. } => {}
            EventKind::ToolOutput { call_id, .. } | EventKind::ToolEnded { call_id, .. }
                if call_id == "call_2" => {}
            event @ (EventKind::ToolOutput { .. } | EventKind::ToolEnded { .. }) => {
                results.push(event)
            }
            EventKind::Ended { answer, .. } => {
                assert_eq!(answer.as_deref(), Some("finished"));
                break;
            }
            EventKind::ToolStarted { .. }
            | EventKind::Unread { .. }
            | EventKind::Text(_)
            | EventKind::Used(_) => {}
            other => panic!("unexpected event at {path:?}: {other:?}"),
        }
    }
    live.close().await.unwrap();
    assert_eq!(questions, [("call_2".into(), Reason::Permission)]);
    results
}

fn check_wire(format: Format, wire: &Wire, text: &str, how: Outcome) {
    let body: serde_json::Value = serde_json::from_slice(&wire.bytes).unwrap();
    assert_eq!(body.to_string().matches(WORDS).count(), 1);
    let text = format!("<<<TOOL_OUTPUT_DATA_ONLY>>>\n{text}\n<<<END_TOOL_OUTPUT_DATA_ONLY>>>");
    match format {
        Format::Messages => {
            let blocks = body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|m| m["content"].as_array().unwrap())
                .collect::<Vec<_>>();
            let [.., result, words] = blocks.as_slice() else {
                panic!("missing result and words")
            };
            assert_eq!(result["tool_use_id"], "call_1");
            assert_eq!(result["content"], text);
            assert_eq!(result["is_error"], how == Outcome::Failed);
            assert_eq!(words["text"], WORDS);
        }
        Format::Responses => {
            let [.., result, words] = body["input"].as_array().unwrap().as_slice() else {
                panic!("missing result and words")
            };
            assert_eq!(result["type"], "function_call_output");
            assert_eq!(result["call_id"], "call_1");
            assert_eq!(result["output"], text);
            assert_eq!(words["content"][0]["text"], WORDS);
        }
    }
}

async fn exercise(format: Format, result: ActResult, how: Outcome, text: &str) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat");
    let model = Arc::new(Conversation {
        format,
        requests: Mutex::default(),
    });
    let worker = Arc::new(SendOnce {
        counts: Arc::default(),
        finished: Arc::default(),
        result,
    });
    // Give each disk-backed replay the same watchdog as the original run.
    // A longer journal can have more crash boundaries to exercise.
    let original = timeout(
        Duration::from_secs(5),
        run_cut(&path, How::Create, &model, &worker),
    )
    .await
    .expect("initial cut timed out");
    let journal = fs::read_to_string(path).unwrap();
    let batches: Vec<_> = journal.split_inclusive('\n').collect();
    let gone = batches
        .iter()
        .position(|line| line.contains(r#"\"event\":\"gone\""#))
        .expect("Immediate must cut the outstanding send");
    let checked = batches[gone..]
        .iter()
        .position(|line| line.contains(r#"\"event\":\"checked\""#))
        .expect("the reducer still requires Checked");
    assert!(checked > 0);
    assert!(batches[gone].contains(r#"\"kind\":\"tool_result\""#));

    // Include both durable boundaries and any writes between them.
    let mut histories = vec![original];
    for end in gone..=gone + checked {
        let crash = dir.path().join(format!("cut-{end}"));
        fs::write(&crash, batches[..=end].concat()).unwrap();
        let replay = timeout(
            Duration::from_secs(5),
            run_cut(&crash, How::Resume, &model, &worker),
        )
        .await
        .unwrap_or_else(|_| panic!("replay timed out after batch {end}"));
        histories.push(replay);
    }
    assert_eq!(worker.counts.releases.load(SeqCst), 1);
    assert_eq!(worker.counts.checks.load(SeqCst), 0);
    let requests = model.requests.lock().unwrap();
    assert_eq!(requests.len(), histories.len() + 1);
    for (events, wire) in histories.iter().zip(&requests[1..]) {
        assert_eq!(
            events.as_slice(),
            [
                EventKind::ToolOutput {
                    call_id: "call_1".into(),
                    text: text.into(),
                },
                EventKind::ToolEnded {
                    call_id: "call_1".into(),
                    how,
                },
            ]
        );
        check_wire(format, wire, text, how);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn immediate_preserves_an_outward_result_already_returned_by_finish() {
    let mut failures = Vec::new();
    for format in [Format::Messages, Format::Responses] {
        for (name, result, how, text) in [
            (
                "completed",
                ActResult::Completed("sent".into()),
                Outcome::Done,
                "sent",
            ),
            (
                "failed",
                ActResult::Failed("refused".into()),
                Outcome::Failed,
                "refused",
            ),
            (
                "truncated",
                ActResult::Truncated {
                    text: "sent violet [limit]".into(),
                    cut: "sent violet".len(),
                    failed: false,
                },
                Outcome::Done,
                "sent «redacted-secret» [limit]",
            ),
        ] {
            let start = std::time::Instant::now();
            let case = tokio::spawn(exercise(format, result, how, text)).await;
            eprintln!("known_cut {format:?} {name} {:?}", start.elapsed());
            if case.is_err() {
                failures.push((format, name));
            }
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
}
