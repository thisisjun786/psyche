// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use interruptions::scenarios::scenario;

const SEND: &str = "send_slow";
const WORDS: &str = "change the destination";

// Decide from the request so a fresh model can resume at any durable step.
struct Repeat;

impl Model for Repeat {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        common::render(request)
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async move {
            let body: serde_json::Value = serde_json::from_slice(&wire.bytes).unwrap();
            let blocks = body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|m| m["content"].as_array().unwrap());
            let results: Vec<_> = blocks
                .clone()
                .filter_map(|b| b["tool_use_id"].as_str())
                .collect();
            if !results.is_empty() {
                assert_eq!(blocks.filter(|b| b["text"] == WORDS).count(), 1);
            }
            let call = |id: &str| {
                Piece::Block(Block::Call {
                    item_id: None,
                    id: id.into(),
                    tool: SEND.into(),
                    args: Json(ARGS.into()),
                })
            };
            let pieces = match results.as_slice() {
                [] => [call("original"), Piece::End(Stop::Calls)],
                ["original"] => [call("retry"), Piece::End(Stop::Calls)],
                ["original", "retry"] => [Piece::Text("finished".into()), Piece::End(Stop::Done)],
                other => panic!("unexpected tool results {other:?}"),
            };
            Ok(Box::new(Pieces(pieces.into_iter())) as Box<dyn Answering>)
        })
    }
}

async fn finish(path: &Path, how: How, starts: &Arc<Counts>) {
    let (mut parts, _, _) = fixture(path, Repeat, false);
    // Keep the ledger at the release gate across all restarts.
    parts.hands = Some(Arc::new(Hands {
        journal: path.to_owned(),
        counts: starts.clone(),
    }));
    let first = (how == How::Create).then(|| ("go".into(), Delivery::Immediate));
    let live = Icarus::new(parts)
        .open(key(), opening(SEND), how, first)
        .await
        .unwrap();
    let mut events = live.events();
    if how == How::Create {
        starts.first_started.notified().await;
        assert!(matches!(
            next_action(&mut events).await,
            EventKind::ToolStarted { call_id, .. } if call_id == "original"
        ));
        live.say(WORDS, Delivery::Immediate).await.unwrap();
    }
    loop {
        match next_action(&mut events).await {
            EventKind::Question {
                id,
                call_id,
                call,
                reason: Reason::Unknown,
                ..
            } => {
                assert_eq!(call_id, "retry");
                assert_eq!(call.tool, SEND);
                assert_eq!(call.args, ARGS);
                assert_eq!(live.answer(id, Decision::No).await, Ok(Status::Taken));
            }
            EventKind::QuestionClosed { yes: false, .. }
            | EventKind::ToolEnded {
                how: Outcome::Unknown,
                ..
            } => {}
            EventKind::Ended { answer, .. } => {
                assert_eq!(answer.as_deref(), Some("finished"));
                break;
            }
            other => panic!("unexpected event at {path:?}: {other:?}"),
        }
    }
    live.close().await.unwrap();
    assert_eq!(*starts.ledger.lock().unwrap(), [SEND]);

    // A question or its refusal may already have been durable at the crash.
    let mut history = live.events_after(0);
    let mut questions = Vec::new();
    let mut results = Vec::new();
    while let Some(event) = history.recv().await {
        match event.kind {
            EventKind::Question {
                call_id, reason, ..
            } => questions.push((call_id, reason)),
            EventKind::ToolEnded { call_id, how } => results.push((call_id, how)),
            _ => {}
        }
    }
    assert_eq!(questions, [("retry".into(), Reason::Unknown)]);
    assert_eq!(
        results,
        [
            ("original".into(), Outcome::Unknown),
            ("retry".into(), Outcome::Unknown)
        ]
    );
}

#[tokio::test]
async fn a_cut_outward_act_is_never_run_again_by_itself() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat");
    let starts = Arc::new(Counts::default());
    timeout(Duration::from_secs(5), finish(&path, How::Create, &starts))
        .await
        .expect("Immediate did not interrupt the original send");
    assert_eq!(starts.checks.load(SeqCst), 1);

    // Each physical line is one sync. Resume every prefix from the arrival
    // through the last write before Ended, without resubmitting the words.
    let journal = fs::read_to_string(path).unwrap();
    let mut prefix = String::new();
    let mut cuts = 0;
    for (index, batch) in journal.split_inclusive('\n').enumerate() {
        if batch.contains(r#"\"kind\":\"ended\""#) {
            break;
        }
        prefix.push_str(batch);
        if !prefix.contains(WORDS) {
            continue;
        }
        let crash = dir.path().join(format!("cut-{index}"));
        fs::write(&crash, &prefix).unwrap();
        timeout(Duration::from_secs(5), finish(&crash, How::Resume, &starts))
            .await
            .unwrap_or_else(|_| panic!("recovery stalled after batch {index}"));
        cuts += 1;
    }
    assert!(cuts > 0);
}

struct CaptureCut(Hands);
struct CapturePending(Waiting);
struct CaptureRunning(PathBuf, Box<dyn Running>);

impl Tools for CaptureCut {
    fn launch(&self, begun: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>> {
        Box::pin(async move {
            Ok(Box::new(CapturePending(Waiting {
                journal: self.0.journal.clone(),
                counts: self.0.counts.clone(),
                begun,
            })) as Box<dyn Pending>)
        })
    }

    fn reopen<'a>(&'a self, identity: &'a Identity) -> BoxFuture<'a, Reopened> {
        self.0.reopen(identity)
    }

    fn check<'a>(&'a self, gone: Gone<'a>) -> BoxFuture<'a, Effect> {
        self.0.check(gone)
    }
}

impl Pending for CapturePending {
    fn identity(&self) -> Identity {
        self.0.identity()
    }

    fn release(self: Box<Self>, permit: Release<'_>) -> Option<Box<dyn Running>> {
        let path = self.0.journal.clone();
        let running = Box::new(self.0).release(permit)?;
        Some(Box::new(CaptureRunning(path, running)))
    }
}

impl Running for CaptureRunning {
    fn finish(&mut self) -> BoxFuture<'_, ActResult> {
        self.1.finish()
    }

    fn stop(self: Box<Self>) -> BoxFuture<'static, Stopped> {
        // Cut has reached the process, but it has not confirmed Gone.
        fs::copy(&self.0, self.0.with_extension("cut")).unwrap();
        self.1.stop()
    }
}

#[tokio::test]
async fn a_crash_between_cut_and_gone_keeps_the_words() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat");
    let crash = path.with_extension("cut");
    timeout(Duration::from_secs(5), async {
        let (mut parts, counts) = scenario(&path, &[&[SEND]], false);
        parts.hands = Some(Arc::new(CaptureCut(Hands {
            journal: path.clone(),
            counts: counts.clone(),
        })));
        let first = Some(("go".into(), Delivery::Immediate));
        let live = Icarus::new(parts)
            .open(key(), opening(SEND), How::Create, first)
            .await
            .unwrap();
        counts.first_started.notified().await;
        live.say(WORDS, Delivery::Immediate).await.unwrap();
        let mut events = live.events();
        while !matches!(next_action(&mut events).await, EventKind::Ended { .. }) {}
        live.close().await.unwrap();
        assert_eq!(*counts.ledger.lock().unwrap(), [SEND]);
        let snapshot = fs::read_to_string(&crash).unwrap();
        assert!(snapshot.contains(WORDS));
        assert!(!snapshot.contains(r#"\"event\":\"gone\""#));

        let (parts, resumed) = scenario(&crash, &[], false);
        let live = Icarus::new(parts)
            .open(key(), opening(SEND), How::Resume, None)
            .await
            .unwrap();
        let mut events = live.events();
        assert_eq!(
            next_action(&mut events).await,
            EventKind::ToolEnded {
                call_id: "a_0".into(),
                how: Outcome::Unknown,
            }
        );
        let EventKind::Ended {
            answer: Some(text), ..
        } = next_action(&mut events).await
        else {
            panic!("missing answer after cut");
        };
        assert_eq!(text.matches(WORDS).count(), 1);
        live.close().await.unwrap();
        assert_eq!(resumed.checks.load(SeqCst), 1);
        assert!(resumed.ledger.lock().unwrap().is_empty());
    })
    .await
    .expect("cut or recovery stalled");
}
