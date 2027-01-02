// SPDX-License-Identifier: AGPL-3.0-only
use psys_loop::{Do, Limits as RunLimits, Run, State, Why};
use psys_model::collect;
use psys_outlets::{
    BoxFuture,
    model::Answering,
    replay::replay,
    seat_test::block,
    usage::{Attempt, receipt},
    wire::{affinity, wire},
};
use psys_permission::{Gate, Rules};
use psys_session_journal::{FileStore, Session};
use psys_types::{
    events::{Event, ModelError as RunError, for_run},
    *,
};
use std::{fs, path::PathBuf};

struct Script(std::vec::IntoIter<Result<Piece, &'static str>>);

impl Answering for Script {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async {
            self.0.next().map(|frame| {
                frame.map_err(|code| match code {
                    "server_error" => ModelError::Later { after_ms: Some(50) },
                    other => ModelError::Fatal(other.into()),
                })
            })
        })
    }
}

struct NoCalls;
impl Rules for NoCalls {
    fn may(&self, _: &SessionKey, call: &Call, _: bool) -> Option<bool> {
        panic!("unexpected permission check for {call:?}")
    }
}

struct Journal(PathBuf);
impl Drop for Journal {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

impl Journal {
    fn open(&self) -> Session<FileStore> {
        let key = SessionKey {
            owner: Owner::new("desk", "reader", "scribe").unwrap(),
            name: "interrupted".into(),
        };
        let gate = Gate::new(Box::new(NoCalls));
        block(Session::open(
            key,
            RunId(1),
            &gate,
            FileStore::open(&self.0).unwrap(),
        ))
        .unwrap()
    }
}

fn step(session: &mut Session<FileStore>, run: &mut Run, event: Event) -> Vec<Do> {
    let effects = run.on(event.clone());
    if effects.contains(&Do::Write) {
        block(session.record(Entry::Loop(event))).unwrap();
    }
    effects
}

fn send(
    session: &mut Session<FileStore>,
    attempt: u64,
    frames: Vec<Result<Piece, &'static str>>,
    previous: Option<(&Wire, &Receipt)>,
) -> (Wire, Event) {
    let (format, request, reset) = replay(session.key(), session.items().unwrap()).unwrap();
    let sent = wire(&request, format, &affinity(&request, b"installation")).unwrap();
    let mut stream = Script(frames.into_iter());
    let mut observed = Vec::new();
    let mut usage = Usage::default();
    let result = block(collect(&mut stream, &Cancel::default(), |piece| {
        if let Piece::Usage(counts) = piece {
            usage = counts.clone();
        }
        observed.push(piece.clone());
        Ok(())
    }));
    let sent_ms = attempt * 100;
    let used = receipt(
        Attempt {
            rejected: false,
            request: 1,
            attempt,
            model: &request.model,
            format,
            sent_ms,
            first_piece_ms: Some(sent_ms + 1),
            ended_ms: sent_ms + 5,
            reset,
        },
        &sent,
        usage,
        previous,
    );
    block(session.record(Entry::Used(Box::new(used)))).unwrap();
    let event = match result {
        Err(ModelError::Later { after_ms: Some(50) }) => {
            let [Piece::Usage(_), Piece::Block(first), Piece::Block(second)] = &observed[..] else {
                panic!("missing partial calls: {observed:?}")
            };
            assert_eq!(first, second);
            Event::Failed {
                attempt,
                error: RunError::Later,
            }
        }
        Ok(pieces) => {
            let [Piece::Text(text), Piece::End(Stop::Done)] = &pieces[..] else {
                panic!("unexpected released pieces: {pieces:?}")
            };
            block(session.record(Entry::Answer {
                request: 1,
                attempt,
                answer: Answer {
                    blocks: vec![Block::Text(text.clone())],
                    end: Some(Stop::Done),
                    native_stop: Some("completed".into()),
                },
            }))
            .unwrap();
            Event::Answered { attempt }
        }
        Err(error) => panic!("unexpected stream error: {error:?}"),
    };
    (sent, event)
}

#[test]
fn repeated_partial_arguments_then_server_error_survive_as_one_retry() {
    let path =
        std::env::temp_dir().join(format!("icarus-{}-interrupted.jsonl", std::process::id()));
    fs::File::create_new(&path).unwrap();
    let journal = Journal(path);
    let mut session = journal.open();
    let limits = RunLimits {
        turns: 1,
        retries: 1,
        deaths: 1,
        all_deaths: 1,
    };
    let opening = Opening {
        affinity: session.key().clone(),
        format: Format::Responses,
        model: "model-a".into(),
        effort: "high".into(),
        thinking: None,
        max_output: 4096,
        lane: Lane("review".into()),
        fixed: "Review files.".into(),
        tail: String::new(),
        tools: vec![Tool {
            name: "read".into(),
            about: "Read a file".into(),
            schema: Json(r#"{"type":"object"}"#.into()),
        }],
        shape: None,
        grant: ChildGrant {
            tools: vec!["read".into()],
            folder: "/work".into(),
            limits: Limits {
                turns: limits.turns,
                retries: limits.retries,
                deaths: limits.deaths,
                all_deaths: limits.all_deaths,
                ms: 5000,
            },
        },
        parent: None,
    };
    block(session.record(Entry::Opened(Box::new(opening)))).unwrap();
    let message = Message {
        id: MessageId(1),
        delivery: Delivery::Boundary,
        text: "Review the file.".into(),
        files: vec![],
        speaker: None,
    };
    let said = Event::Said {
        id: message.id,
        delivery: message.delivery,
    };
    block(session.record(Entry::Words(message))).unwrap();
    block(session.record(Entry::Placed(MessageId(1)))).unwrap();
    let mut live = Run::new(limits);
    assert_eq!(step(&mut session, &mut live, said), [Do::Write]);
    assert_eq!(
        step(&mut session, &mut live, Event::Go),
        [Do::Write, Do::Prepare { attempt: 1 }]
    );
    assert_eq!(
        step(&mut session, &mut live, Event::Ready { attempt: 1 }),
        [Do::Write, Do::CallModel { attempt: 1 }]
    );
    let partial = Piece::Block(Block::Call {
        id: "broken-call".into(),
        item_id: Some("fc_1".into()),
        tool: "read".into(),
        args: Json(r#"{"path":"unfinished"#.into()),
    });
    let frames = vec![
        Ok(Piece::Usage(Usage {
            input: Some(23),
            ..Usage::default()
        })),
        Ok(partial.clone()),
        Ok(partial),
        Err("server_error"),
    ];
    let (first, failed) = send(&mut session, 1, frames, None);
    let scheduled = step(&mut session, &mut live, failed);
    assert_eq!(scheduled, [Do::Write, Do::WakeLater { attempt: 1 }]);
    assert_eq!(live.state, State::Parked);
    assert!(live.acts.is_empty());
    assert!(live.consumed.is_empty());

    // Lose the timer after the failure is durable. Keep live only as an oracle.
    drop(session);
    let mut session = journal.open();
    let items = session.items().unwrap().to_vec();
    let (mut restored, last) = Run::restore(limits, for_run(session.run(), &items));
    assert_eq!(restored, live);
    assert_eq!(last, scheduled);
    assert_eq!(restored.on(Event::PowerOn), scheduled[1..]);
    let Entry::Used(prior) = &items[items.len() - 2].event else {
        panic!("missing failed attempt receipt")
    };
    assert_eq!(
        (prior.request, prior.attempt, prior.plain),
        (1, 1, Some(23))
    );
    assert_eq!(prior.output, None);

    for (event, expected) in [
        (Event::Wake { attempt: 1 }, Do::Prepare { attempt: 2 }),
        (Event::Ready { attempt: 2 }, Do::CallModel { attempt: 2 }),
    ] {
        let effects = step(&mut session, &mut restored, event.clone());
        assert_eq!(effects, live.on(event));
        assert_eq!(effects, [Do::Write, expected]);
    }
    let frames = vec![Ok(Piece::Text("Done.".into())), Ok(Piece::End(Stop::Done))];
    let (retry, answered) = send(&mut session, 2, frames, Some((&first, prior)));
    assert_eq!(retry, first);
    let effects = step(&mut session, &mut restored, answered.clone());
    assert_eq!(effects, live.on(answered));
    assert_eq!(effects, [Do::Cut(1), Do::Write]);
    assert_eq!(restored, live);
    assert_eq!(restored.why, Why::Answer);
    assert_eq!(restored.consumed, [MessageId(1)]);
    assert!(restored.acts.is_empty());

    drop(session);
    let session = journal.open();
    let items = session.items().unwrap();
    assert_eq!(Run::restore(limits, for_run(session.run(), items)).0, live);
    assert_eq!(
        session.read().len(),
        items.len(),
        "unexpected launch or grant"
    );
    let mut attempts = vec![];
    let mut answers = vec![];
    for item in items {
        match &item.event {
            Entry::Opened(_) | Entry::Words(_) | Entry::Placed(_) | Entry::Loop(_) => {}
            Entry::Used(r) => attempts.push((r.request, r.attempt)),
            Entry::Answer {
                attempt, answer, ..
            } => {
                assert_eq!(answer.blocks, [Block::Text("Done.".into())]);
                answers.push(*attempt);
            }
            other => panic!("unexpected journal entry: {other:?}"),
        }
    }
    assert_eq!(attempts, [(1, 1), (1, 2)]);
    assert_eq!(answers, [2]);
    let disk = fs::read_to_string(&journal.0).unwrap();
    assert!(!disk.contains("broken-call"));
    assert!(!disk.contains("unfinished"));
}
