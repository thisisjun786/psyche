// SPDX-License-Identifier: AGPL-3.0-only
use super::*;

const READS: [(&str, &str); 3] = [
    ("human_no", "read_fast"),
    ("rule_no", "read_denied"),
    ("human_yes", "read"),
];

struct Conversation(Format);

struct AfterCut(Format, &'static str);

impl Model for AfterCut {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        psyche_outlets::wire::wire_after(request, self.0, "stable", None)
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async move {
            let body = std::str::from_utf8(&wire.bytes).unwrap();
            if self.1 == "read_slow" && body.contains("\"limited\"") {
                assert_eq!(body.matches("change course").count(), 1);
            }
            let next = [("limited", self.1), ("second", "read"), ("third", "read")]
                .into_iter()
                .find(|(id, _)| !body.contains(&format!("\"{id}\"")));
            let pieces = if let Some((id, name)) = next {
                [
                    Piece::Block(Block::Call {
                        id: id.into(),
                        item_id: None,
                        tool: name.into(),
                        args: Json(ARGS.into()),
                    }),
                    Piece::End(Stop::Calls),
                ]
            } else {
                let text = if body.contains("continue here") {
                    "continued"
                } else {
                    "finished"
                };
                [Piece::Text(text.into()), Piece::End(Stop::Done)]
            };
            Ok(Box::new(Pieces(pieces.into_iter())) as Box<dyn Answering>)
        })
    }
}

async fn after_cut(path: &Path, format: Format, how: How, first: &'static str) {
    let (parts, _, counts) = fixture(path, AfterCut(format, first), false);
    let mut settings = opening(first);
    settings.format = format;
    settings.tools.extend(opening("read").tools);
    settings.grant.tools.push("read".into());
    settings.grant.limits.turns = 8;
    let (prompt, expected) = if how == How::Create {
        ("start", "finished")
    } else {
        ("continue here", "continued")
    };
    let live = Icarus::new(parts)
        .open(
            key(),
            settings,
            how,
            Some((prompt.into(), Delivery::Boundary)),
        )
        .await
        .unwrap_or_else(|error| panic!("{format:?} {path:?}: {error:?}"));
    let mut events = live.events();
    if how == How::Create && first == "read_slow" {
        counts.first_started.notified().await;
        live.say("change course", Delivery::Immediate)
            .await
            .unwrap();
    }
    loop {
        match next_action(&mut events).await {
            EventKind::ToolStarted { .. } | EventKind::ToolEnded { .. } => {}
            EventKind::Ended {
                answer: Some(text), ..
            } if text == expected => break,
            EventKind::Ended {
                answer: Some(text), ..
            } if how == How::Resume && text == "finished" => {}
            other => panic!("{format:?} {path:?}: {other:?}"),
        }
    }
    live.close().await.unwrap();
    let mut history = live.events_after(0);
    let mut results = Vec::new();
    while let Some(event) = history.recv().await {
        if let EventKind::ToolEnded { call_id, how } = event.kind {
            results.push((event.run, call_id, how));
        }
    }
    assert_eq!(
        results,
        [
            (RunId(1), "limited".into(), Outcome::Cut),
            (RunId(1), "second".into(), Outcome::Done),
            (RunId(1), "third".into(), Outcome::Done),
        ]
    );
    if how == How::Resume {
        assert!(
            !counts
                .ledger
                .lock()
                .unwrap()
                .iter()
                .any(|name| name == first)
        );
    }
}

async fn timed_cut(path: &Path, format: Format, how: How, first_tool: &'static str) {
    timeout(
        Duration::from_secs(5),
        after_cut(path, format, how, first_tool),
    )
    .await
    .unwrap_or_else(|_| panic!("{format:?} {first_tool} {how:?} stalled at {path:?}"));
}

async fn replay_cut(format: Format, first_tool: &'static str) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat");
    timed_cut(&path, format, How::Create, first_tool).await;
    let journal = fs::read_to_string(&path).unwrap();
    let first = journal
        .find(if first_tool == "read_slow" {
            "change course"
        } else {
            r#"\"how\":\"cut\""#
        })
        .unwrap();
    let mut failures = vec![];
    for (end, _) in journal.match_indices('\n').filter(|(end, _)| *end > first) {
        let copy = dir.path().join(format!("prefix-{}", end + 1));
        fs::write(&copy, &journal[..=end]).unwrap();
        let task = tokio::spawn(async move {
            timed_cut(&copy, format, How::Resume, first_tool).await;
        });
        if task.await.is_err() {
            failures.push(end + 1);
        }
    }
    assert!(
        failures.is_empty(),
        "{format:?} failed prefixes {failures:?}"
    );
    timed_cut(&path, format, How::Resume, first_tool).await;
}

#[tokio::test]
async fn limited_read_replays_after_two_more_calls() {
    for format in [Format::Messages, Format::Responses] {
        let start = std::time::Instant::now();
        replay_cut(format, "read_limited").await;
        eprintln!("limited_read {format:?} {:?}", start.elapsed());
    }
}

#[tokio::test]
async fn immediate_read_cut_replays_after_two_more_calls() {
    for format in [Format::Messages, Format::Responses] {
        let start = std::time::Instant::now();
        replay_cut(format, "read_slow").await;
        eprintln!("immediate_read {format:?} {:?}", start.elapsed());
    }
}

impl Model for Conversation {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        self.wire_after(request, None)
    }

    fn wire_after(&self, request: &Request, prior: Option<&Receipt>) -> Result<Wire, ModelError> {
        psyche_outlets::wire::wire_after(request, self.0, "stable", prior)
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async move {
            // A fresh model may see any turn, including a pending tool result.
            let body = std::str::from_utf8(&wire.bytes).unwrap();
            let reply: Box<dyn Answering> = if body.contains("\"human_yes\"") {
                let text = if body.contains("boundary words") {
                    "resumed answer"
                } else {
                    "original answer"
                };
                Box::new(Pieces(
                    [Piece::Text(text.into()), Piece::End(Stop::Done)].into_iter(),
                ))
            } else {
                let [a, b, c] = READS.map(|(id, tool)| {
                    Piece::Block(Block::Call {
                        item_id: None,
                        id: id.into(),
                        tool: tool.into(),
                        args: Json(ARGS.into()),
                    })
                });
                Box::new(Pieces([a, b, c, Piece::End(Stop::Calls)].into_iter()))
            };
            Ok(reply)
        })
    }
}

struct ApprovedOnly(Hands);

impl Tools for ApprovedOnly {
    fn launch(&self, begun: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>> {
        assert_eq!(begun.call().tool, "read", "refused read launched");
        self.0.launch(begun)
    }

    fn reopen<'a>(&'a self, identity: &'a Identity) -> BoxFuture<'a, Reopened> {
        self.0.reopen(identity)
    }

    fn check<'a>(&'a self, gone: Gone<'a>) -> BoxFuture<'a, Effect> {
        self.0.check(gone)
    }
}

async fn finish(path: &Path, format: Format, how: How) {
    let (mut parts, _, counts) = fixture(path, Conversation(format), true);
    parts.hands = Some(Arc::new(ApprovedOnly(Hands {
        journal: path.to_owned(),
        counts: counts.clone(),
    })));
    let mut settings = opening(READS[0].1);
    settings.format = format;
    for &(_, name) in &READS[1..] {
        settings.tools.extend(opening(name).tools);
        settings.grant.tools.push(name.into());
    }
    let (words, expected) = if how == How::Resume {
        ("boundary words", "resumed answer")
    } else {
        ("go", "original answer")
    };
    let first = Some((words.into(), Delivery::Boundary));
    let live = Icarus::new(parts)
        .open(key(), settings, how, first)
        .await
        .unwrap();
    let mut events = live.events();
    loop {
        match next_action(&mut events).await {
            EventKind::Question {
                id,
                call_id,
                call,
                reason: Reason::Permission,
                ..
            } => {
                let decision = match (call_id.as_str(), call.tool.as_str()) {
                    ("human_yes", "read") => Decision::Yes,
                    ("human_no", "read_fast") => Decision::No,
                    other => panic!("unexpected question {other:?}"),
                };
                assert_eq!(live.answer(id, decision).await, Ok(Status::Taken));
            }
            EventKind::ToolStarted { call_id, .. } => assert_eq!(call_id, "human_yes"),
            EventKind::QuestionClosed { .. } | EventKind::ToolEnded { .. } => {}
            EventKind::Ended { answer, .. }
                if how == How::Resume && answer.as_deref() == Some("original answer") =>
            {
                // The previous answer may already be durable without Ended.
                // Continue through the new words in the following run.
            }
            EventKind::Ended { answer, .. } => {
                assert_eq!(answer.as_deref(), Some(expected));
                break;
            }
            other => panic!("unexpected event {other:?}"),
        }
    }
    live.close().await.unwrap();

    // Include results on both sides of the cut, including late tool results.
    let mut history = live.events_after(0);
    let mut results = Vec::new();
    let mut launches = 0;
    while let Some(event) = history.recv().await {
        if let EventKind::ToolEnded { call_id, how } = event.kind {
            if call_id == "human_yes" && event.seq.unwrap() > live.opened_at() {
                launches += 1;
            }
            results.push((call_id, how));
        }
    }
    results.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        results,
        [
            ("human_no".to_owned(), Outcome::Blocked),
            ("human_yes".to_owned(), Outcome::Done),
            ("rule_no".to_owned(), Outcome::Blocked),
        ]
    );
    assert_eq!(counts.launches.load(SeqCst), launches);
    assert_eq!(counts.releases.load(SeqCst), launches);
}

#[tokio::test]
async fn boundary_recovers_every_physical_cut_of_mixed_read_permissions() {
    let mut journals = Vec::new();
    for format in [Format::Messages, Format::Responses] {
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("original");
        timeout(
            Duration::from_secs(5),
            finish(&original, format, How::Create),
        )
        .await
        .expect("original run stalled");
        let journal = fs::read_to_string(original).unwrap();
        assert!(journal.ends_with('\n'));
        let mut prefix = String::new();
        for (index, batch) in journal.split_inclusive('\n').enumerate() {
            prefix.push_str(batch);
            let cut = index + 1;
            let path = dir.path().join(format!("cut-{cut}"));
            fs::write(&path, &prefix).unwrap();
            timeout(Duration::from_secs(5), finish(&path, format, How::Resume))
                .await
                .unwrap_or_else(|_| panic!("{format:?} stalled after line {cut}"));
        }
        eprintln!(
            "{format:?}: recovered {} physical cuts",
            journal.lines().count()
        );
        journals.push(journal);
    }

    // Exercise every historical split before enforcing the new batch layout.
    for journal in journals {
        let mut questions = 0;
        for batch in journal.lines() {
            let asks = batch.matches(r#"\"event\":\"ask\""#).count();
            let written = batch.matches(r#"\"kind\":\"question\""#).count();
            assert_eq!(asks, written, "split permission batch: {batch}");
            questions += written;
        }
        assert_eq!(questions, 2);
    }
}
