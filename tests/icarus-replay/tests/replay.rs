// SPDX-License-Identifier: AGPL-3.0-only
use psyche_outlets::{
    replay::replay,
    seat_test::block,
    store::StoreError,
    wire::{affinity, front, wire},
};
use psyche_permission::{Gate, Rules};
use psyche_record::{FileStore, Session};
use psyche_types::*;
use std::{fs, path::PathBuf};

struct Deny;
impl Rules for Deny {
    fn may(&self, _: &SessionKey, _: &Call, _: bool) -> Option<bool> {
        Some(false)
    }
}

struct Journal(PathBuf);
impl Journal {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("icarus-{}-{name}.jsonl", std::process::id()));
        fs::File::create_new(&path).unwrap();
        Self(path)
    }

    fn open(&self) -> Session<FileStore> {
        self.open_run(RunId(1))
    }

    fn open_run(&self, run: RunId) -> Session<FileStore> {
        let key = SessionKey {
            owner: Owner::new("desk", "reader", "scribe").unwrap(),
            name: "parent".into(),
        };
        let gate = Gate::new(Box::new(Deny));
        let session = block(Session::open(
            key,
            run,
            &gate,
            FileStore::open(&self.0).unwrap(),
        ))
        .unwrap();
        assert!(!session.torn());
        session
    }
}
impl Drop for Journal {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn grant() -> ChildGrant {
    ChildGrant {
        tools: vec!["read".into(), "delegate".into()],
        folder: "/work".into(),
        limits: Limits {
            turns: 4,
            retries: 1,
            deaths: 1,
            all_deaths: 2,
            ms: 5000,
        },
    }
}

fn words(id: u64, text: &str) -> Entry {
    Entry::Words(Message {
        id: MessageId(id),
        delivery: Delivery::Boundary,
        text: text.into(),
    })
}

fn start(file: &Journal, format: Format) -> Session<FileStore> {
    let mut session = file.open();
    let opening = Opening {
        affinity: session.key().clone(),
        format,
        model: "model-a".into(),
        effort: "high".into(),
        thinking: (format == Format::Messages).then(|| Json(r#"{"type":"adaptive"}"#.into())),
        max_output: 4096,
        lane: Lane("review".into()),
        fixed: "Review files.".into(),
        tail: "Use short sentences.".into(),
        tools: grant()
            .tools
            .into_iter()
            .map(|name| Tool {
                about: format!("Run {name}"),
                name,
                schema: Json(r#"{ "type": "object" }"#.into()),
            })
            .collect(),
        shape: None,
        grant: grant(),
        parent: None,
    };
    block(session.record(Entry::Opened(Box::new(opening)))).unwrap();
    block(session.record(words(1, "Compare the two files."))).unwrap();
    block(session.record(Entry::Placed(MessageId(1)))).unwrap();
    session
}

fn render(format: Format, request: &Request) -> Wire {
    wire(request, format, &affinity(request, b"installation")).unwrap()
}

fn rebuild(file: &Journal) -> Wire {
    let session = file.open();
    let items = session.items().unwrap();
    let (format, request, reset) = replay(session.key(), items).unwrap();
    assert_eq!(reset, None);
    let Entry::Used(receipt) = &items[3].event else {
        panic!("missing receipt")
    };
    let (_, original, _) = replay(session.key(), &items[..3]).unwrap();
    assert_eq!(receipt.format, format);
    assert_eq!(
        (receipt.front_len, receipt.front),
        front(&render(format, &original))
    );
    render(format, &request)
}

fn round_trip(format: Format) {
    let file = Journal::new(format.name());
    let hidden = "private-fixture-value-long-enough";
    let mut session = start(&file, format).with_hidden(vec![hidden.into()]);
    let (actual, mut request, reset) = replay(session.key(), session.items().unwrap()).unwrap();
    assert_eq!(actual, format);
    let first = render(format, &request);
    let (front_len, front) = front(&first);
    let receipt = Receipt {
        request: 1,
        attempt: 1,
        model: request.model.clone(),
        format,
        sent_ms: 10,
        first_piece_ms: Some(12),
        ended_ms: 18,
        plain: Some(20),
        read: Some(0),
        written: None,
        output: Some(14),
        actual_model: Some(request.model.clone()),
        account: Some("local".into()),
        front_len,
        front,
        reset,
        rejected: false,
        miss_reason: None,
        cost_usd: None,
        http_status: None,
        retry_after_ms: None,
    };
    block(session.record(Entry::Used(Box::new(receipt)))).unwrap();
    let (raw, stop) = match format {
        Format::Messages => (
            r#"{"type":"thinking", "thinking":"compare","signature":"sig+/="}"#,
            "tool_use",
        ),
        Format::Responses => (
            r#"{"type":"reasoning", "id":"rs_1","encrypted_content":"abc+/=","summary":[]}"#,
            "completed",
        ),
    };
    let args = r#" { "z":1.00e+2, "a":"\u0061" } "#;
    let call = |id: &str, item: &str, input: &str| Block::Call {
        id: id.into(),
        item_id: (format == Format::Responses).then(|| item.to_owned()),
        tool: "read".into(),
        args: Json(input.into()),
    };
    let mut blocks = vec![
        Block::Opaque {
            provider: format.name().into(),
            model: request.model.clone(),
            raw: Json(raw.into()),
        },
        call("call_z", "fc_91", args),
        call("call_a", "fc_72", r#"{"a":"b"}"#),
    ];
    let visible = |text: &str| match format {
        Format::Messages => Block::Text(text.into()),
        Format::Responses => Block::Opaque {
            provider: format.name().into(),
            model: request.model.clone(),
            raw: Json(format!(
                r#"{{"type":"message", "role":"assistant","id":"m1","content":[{{"type":"output_text","text":"{text}","annotations":[]}}, {{"type":"output_text","text":"\u0061"}}]}}"#
            )),
        },
    };
    let key = format!("ghp_{}", "Ab12".repeat(9));
    blocks.insert(1, visible(&format!("Found {key}.")));
    block(session.record(Entry::Answer {
        request: 1,
        attempt: 1,
        answer: Answer {
            blocks: blocks.clone(),
            end: Some(Stop::Calls),
            native_stop: Some(stop.into()),
        },
    }))
    .unwrap();

    // The second read finishes first. It must wait for the first result.
    let second = Entry::ToolResult {
        id: "call_a".into(),
        text: r#"missing {"dsn":"private\u002dfixture-value-long-enough"}"#.into(),
        how: How::Failed,
        view: 0..usize::MAX,
    };
    assert_eq!(
        block(session.record(second.clone())),
        Err(StoreError::Damaged { seq: 6 })
    );
    let follow_up = words(2, "Include the dates.");
    block(session.record(Entry::ToolResult {
        id: "call_z".into(),
        text: format!("found {hidden} end-of-page"),
        how: How::Done,
        view: 0.."found «redacted-secret»".len(),
    }))
    .unwrap();
    block(session.record(follow_up.clone())).unwrap();
    drop(session);
    let mut session = file.open().with_hidden(vec![hidden.into()]);
    assert_eq!(session.items().unwrap()[6].event, follow_up);
    assert_eq!(
        block(session.record(Entry::Placed(MessageId(2)))),
        Err(StoreError::Damaged { seq: 8 })
    );
    block(session.record(second)).unwrap();
    block(session.record(Entry::Note(
        "recall".into(),
        Note {
            text: "Use UTC.".into(),
            from: vec![SourceRef {
                id: "preferences".into(),
                revision: 3,
            }],
            seen: Seen::ModelOnly,
        },
    )))
    .unwrap();
    block(session.record(Entry::Placed(MessageId(2)))).unwrap();

    // Continue the original request independently of the journal decoder.
    blocks[1] = visible("Found «redacted:ghp_…».");
    let Entry::Answer { answer, .. } = &session.items().unwrap()[4].event else {
        panic!("missing recorded answer");
    };
    assert_eq!(answer.blocks, blocks);
    assert!(!fs::read_to_string(&file.0).unwrap().contains(&key));
    request.messages.extend([
        ConversationItem {
            role: Role::Assistant,
            blocks,
        },
        ConversationItem {
            role: Role::User,
            blocks: vec![
                Block::Result {
                    id: "call_z".into(),
                    text: "found «redacted-secret»".into(),
                    error: false,
                },
                Block::Result {
                    id: "call_a".into(),
                    text: r#"missing {"dsn":"«redacted-secret»"}"#.into(),
                    error: true,
                },
                Block::Text("Use UTC.".into()),
            ],
        },
        ConversationItem {
            role: Role::User,
            blocks: vec![Block::Text("Include the dates.".into())],
        },
    ]);
    let uninterrupted = render(format, &request);
    drop(session);
    assert!(!fs::read_to_string(&file.0).unwrap().contains(hidden));
    let cutoff = "found «redacted-secret»".len();
    let fragment = &hidden[..cutoff - 6];
    let journal = file.open().items().unwrap().to_vec();
    let Entry::ToolResult {
        text, view, how, ..
    } = &journal[5].event
    else {
        panic!("missing first result")
    };
    assert_eq!(text, "found «redacted-secret» end-of-page");
    assert_eq!(view, &(0..cutoff));
    assert_eq!(*how, How::Done);
    assert_eq!(journal[5].revision, 1);
    assert!(journal[5].at.0 > 0);
    assert!(!fs::read_to_string(&file.0).unwrap().contains(fragment));
    let next = rebuild(&file);
    assert_eq!(next.bytes, uninterrupted.bytes);
    assert!(first.is_continued_by(&next));
    let body = std::str::from_utf8(&next.bytes).unwrap();
    assert!(body.contains(raw));
    assert!(!body.contains(fragment));
    assert!(!body.contains("end-of-page"));
    match format {
        Format::Messages => assert!(body.contains(args)),
        Format::Responses => {
            assert!(body.contains(r#""arguments":" { \"z\":1.00e+2, \"a\":\"\\u0061\" } ""#));
            assert!(body.contains(r#""call_id":"call_z""#));
            assert!(body.contains(r#""id":"fc_91""#));
        }
    }
}

#[test]
fn messages_replays_signed_thinking_byte_for_byte() {
    round_trip(Format::Messages);
}

#[test]
fn ready_before_power_loss_keeps_the_batch_front() {
    use events::Event;
    for format in [Format::Messages, Format::Responses] {
        let mut prior = None;
        for batch in [false, true] {
            let file = Journal::new("front");
            let mut s = start(&file, format);
            let note = |text: &str| {
                Entry::Note(
                    "fixture".into(),
                    Note {
                        text: text.into(),
                        from: vec![],
                        seen: Seen::Everyone,
                    },
                )
            };
            block(s.record(words(2, "second"))).unwrap();
            let entries = vec![Entry::Placed(MessageId(2)), note("attached")];
            if batch {
                block(s.record_batch(entries)).unwrap();
            } else {
                for entry in entries {
                    block(s.record(entry)).unwrap();
                }
            }
            drop(s);
            let mut s = file.open();
            block(s.record(Entry::Loop(Event::Ready { attempt: 1 }))).unwrap();
            let sent = render(format, &replay(s.key(), s.items().unwrap()).unwrap().1);
            drop(s);
            let mut s = file.open();
            block(s.record_batch(vec![
                Entry::Loop(Event::PowerOn),
                note("new"),
                Entry::Loop(Event::Ready { attempt: 2 }),
            ]))
            .unwrap();
            let (_, request, reset) = replay(s.key(), s.items().unwrap()).unwrap();
            assert_eq!(reset, None);
            let next = render(format, &request);
            assert!(sent.is_continued_by(&next), "{format:?}");
            drop(s);
            let mut s = file.open();
            block(s.record_batch(vec![
                Entry::Loop(Event::PowerOn),
                note("after second crash"),
                words(3, "continue"),
                Entry::Placed(MessageId(3)),
                Entry::Loop(Event::Ready { attempt: 3 }),
            ]))
            .unwrap();
            let (_, request, reset) = replay(s.key(), s.items().unwrap()).unwrap();
            assert_eq!(reset, None);
            let third = render(format, &request);
            assert!(next.is_continued_by(&third));
            assert_eq!(
                request.messages.last().unwrap().blocks,
                [
                    Block::Text("after second crash".into()),
                    Block::Text("continue".into())
                ]
            );
            if let Some(expected) = prior {
                assert_eq!((sent.bytes, next.bytes, third.bytes), expected);
                break;
            }
            prior = Some((sent.bytes, next.bytes, third.bytes));
        }
    }
}

#[test]
fn responses_replays_encrypted_reasoning_byte_for_byte() {
    round_trip(Format::Responses);
}

#[test]
fn late_outcomes_follow_the_uninformed_answer_across_every_reopen() {
    for format in [Format::Messages, Format::Responses] {
        for child in [true, false] {
            let file = Journal::new(&format!("late-{}-{child}", format.name()));
            let s = start(&file, format);
            let tool = if child { "delegate" } else { "read" };
            let call_id = "delayed".to_owned();
            let start_call = Entry::Answer {
                request: 1,
                attempt: 1,
                answer: Answer {
                    blocks: vec![Block::Call {
                        id: call_id.clone(),
                        item_id: None,
                        tool: tool.into(),
                        args: Json("{}".into()),
                    }],
                    end: Some(Stop::Calls),
                    native_stop: None,
                },
            };
            let waiting = if child {
                Entry::ChildStarted(ChildStarted {
                    call_id: call_id.clone(),
                    child: SessionKey {
                        owner: s.key().owner.clone(),
                        name: "child".into(),
                    },
                    grant: grant(),
                    carry: None,
                })
            } else {
                Entry::Question {
                    why: QuestionWhy::Permission,
                    id: QuestionId(1),
                    call_id: call_id.clone(),
                    call: Call {
                        act: Act {
                            id: 0,
                            rev: 0,
                            kind: Kind::Read,
                        },
                        tool: tool.into(),
                        args: "{}".into(),
                    },
                }
            };
            drop(s);
            let append = |entry| {
                let mut s = file.open();
                block(s.record(entry)).unwrap();
                let expected = s.items().unwrap().to_vec();
                drop(s);
                s = file.open();
                assert_eq!(s.items().unwrap(), expected);
            };
            for entry in [
                start_call,
                waiting,
                words(2, "Continue."),
                Entry::Pending {
                    id: call_id.clone(),
                },
                Entry::Placed(MessageId(2)),
                Entry::Loop(events::Event::Ready { attempt: 2 }),
            ] {
                append(entry);
            }
            let mut expected = {
                let s = file.open();
                replay(s.key(), s.items().unwrap()).unwrap().1
            };
            let sent = render(format, &expected);
            if child {
                append(Entry::ChildSettled(ChildSettled {
                    call_id,
                    how: ChildHow::Done,
                    result: "found".into(),
                }));
            } else {
                append(Entry::QuestionClosed {
                    id: QuestionId(1),
                    yes: false,
                });
                append(Entry::ToolResult {
                    id: call_id,
                    text: "denied".into(),
                    how: How::Blocked,
                    view: 0..6,
                });
            }
            let blocks = vec![Block::Text("Still waiting.".into())];
            append(Entry::Answer {
                request: 2,
                attempt: 1,
                answer: Answer {
                    blocks: blocks.clone(),
                    end: Some(Stop::Done),
                    native_stop: None,
                },
            });
            append(Entry::Loop(events::Event::Answered { attempt: 2 }));
            expected.messages.push(ConversationItem {
                role: Role::Assistant,
                blocks,
            });
            let result = if child {
                "delegate (delayed) Done\nfound"
            } else {
                "read (delayed) Blocked\ndenied"
            };
            expected.messages.push(ConversationItem {
                role: Role::User,
                blocks: vec![Block::Text(result.into())],
            });
            let s = file.open();
            let (_, rebuilt, _) = replay(s.key(), s.items().unwrap()).unwrap();
            assert_eq!(rebuilt, expected);
            let next = render(format, &rebuilt);
            assert_eq!(next.bytes, render(format, &expected).bytes);
            assert!(sent.is_continued_by(&next));
        }
    }
}

#[test]
fn reused_id_shortens_only_the_named_result() {
    for format in [Format::Messages, Format::Responses] {
        for (older, expected) in [
            (true, ["old", "new result"]),
            (false, ["old result", "new"]),
        ] {
            let file = Journal::new("reuse");
            let (mut s, summary) = two_runs(&file, format, older);
            block(s.record(Entry::Shortened(summary))).unwrap();
            let project = |session: &Session<FileStore>| {
                let (_, request, _) = replay(session.key(), session.items().unwrap()).unwrap();
                let results: Vec<_> = request
                    .messages
                    .iter()
                    .flat_map(|m| &m.blocks)
                    .filter_map(|b| match b {
                        Block::Result { text, .. } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect();
                assert_eq!(results, expected);
                render(format, &request).bytes
            };
            let bytes = project(&s);
            drop(s);
            assert_eq!(project(&file.open_run(RunId(2))), bytes);
        }
    }
}

fn two_runs(file: &Journal, format: Format, older: bool) -> (Session<FileStore>, Shortened) {
    let call = |id: &str| Entry::Answer {
        request: 1,
        attempt: 1,
        answer: Answer {
            blocks: vec![Block::Call {
                id: id.into(),
                item_id: None,
                tool: "read".into(),
                args: Json("{}".into()),
            }],
            end: Some(Stop::Calls),
            native_stop: None,
        },
    };
    let mut s = start(file, format);
    block(s.record(call("c1"))).unwrap();
    let cut = block(s.record(Entry::ToolResult {
        id: "c1".into(),
        text: "old result".into(),
        how: How::Unknown,
        view: 0..10,
    }))
    .unwrap()
    .seq;
    block(s.record(Entry::Ended {
        why: "done".into(),
        answer: None,
    }))
    .unwrap();
    drop(s);
    let mut s = file.open_run(RunId(2));
    let new = block(s.record_batch(vec![
        call("c1"),
        ActResult::Completed("new result".into()).into_entry("c1".into()),
    ]))
    .unwrap();
    let summary = Shortened {
        cut,
        views: vec![(if older { cut } else { new[1].seq }, 0..3)],
        summary: "prior".into(),
        from: vec![],
        notes: vec![],
        anchors: Anchors {
            unknown_outcomes: vec!["c1".into()],
            ..Anchors::default()
        },
        reason: "limit".into(),
    };
    (s, summary)
}

#[test]
fn protected_result_view_survives_restart_on_both_wires() {
    for format in [Format::Messages, Format::Responses] {
        let file = Journal::new("protected");
        let mut session = start(&file, format);
        let result = Entry::ToolResult {
            id: "a".into(),
            text: "αkeep tail".into(),
            view: 0..11,
            how: How::Unknown,
        };
        block(session.record_batch(vec![
            Entry::Answer {
                request: 1,
                attempt: 1,
                answer: Answer {
                    blocks: vec![Block::Call {
                        id: "a".into(),
                        item_id: None,
                        tool: "read".into(),
                        args: Json("{}".into()),
                    }],
                    end: Some(Stop::Calls),
                    native_stop: None,
                },
            },
            result.clone(),
        ]))
        .unwrap();
        let summary = |views| {
            Entry::Shortened(Shortened {
                cut: 5,
                summary: "prior".into(),
                from: vec![],
                notes: vec![],
                anchors: Anchors {
                    unknown_outcomes: vec!["a".into()],
                    ..Anchors::default()
                },
                views,
                reason: "limit".into(),
            })
        };
        let before = fs::read(&file.0).unwrap();
        for bad in [
            summary(vec![(0, 0..1)]),
            summary(vec![(4, 0..1)]),
            summary(vec![(6, 0..1)]),
            summary(vec![(7, 0..1)]),
            summary(vec![(5, 2..6), (5, 0..2)]),
            summary(vec![(5, 1..2)]),
            summary(vec![(5, 0..usize::MAX)]),
        ] {
            assert_eq!(
                block(session.record(bad)),
                Err(StoreError::Damaged { seq: 6 })
            );
        }
        assert_eq!(fs::read(&file.0).unwrap(), before);
        block(session.record(summary(vec![(5, 2..6)]))).unwrap();
        let project = |s: &Session<FileStore>| {
            let items = s.items().unwrap();
            assert!(
                matches!(&items[4].event,Entry::ToolResult{id,text,view,how:How::Unknown}
                if id=="a" && text=="αkeep tail\n[tool outcome unknown]" && *view==(0..11))
            );
            let (_, request, _) = replay(s.key(), items).unwrap();
            assert!(
                matches!(&request.messages[2].blocks[..],[Block::Result{text,..}] if text=="keep")
            );
            render(format, &request).bytes
        };
        let original = project(&session);
        drop(session);
        assert_eq!(project(&file.open()), original);
    }
}

#[test]
fn seeded_whitespace_across_every_entry_kind() {
    let gaps = [" ", "  ", "\n", "\t", "\r\n", "\u{2003}"];
    let mut seed = 0x1742_0166_u64;
    for (i, gap) in gaps.iter().cycle().take(36).enumerate() {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        let other = gaps[(seed >> 32) as usize % gaps.len()];
        let marker = format!("꽃{i}雪");
        let secret = format!("{marker}{gap}βπ");
        let value = format!("visible {marker}{other}βπ");
        for format in [Format::Messages, Format::Responses] {
            let file = Journal::new("all-fields");
            let mut s = file
                .open()
                .with_hidden(vec![secret.clone(), "azure [tool stopped]".into()]);
            let key = s.key().clone();
            let note = Note {
                text: value.clone(),
                seen: Seen::Everyone,
                from: vec![],
            };
            let id = QuestionId(1);
            let question = |args: String| Entry::Question {
                id,
                why: QuestionWhy::Permission,
                call_id: "late".into(),
                call: Call {
                    act: Act {
                        id: 0,
                        rev: 0,
                        kind: Kind::Read,
                    },
                    tool: "read".into(),
                    args,
                },
            };
            let opening = Opening {
                affinity: key.clone(),
                format,
                model: "model-a".into(),
                effort: "high".into(),
                thinking: None,
                max_output: 4096,
                lane: Lane("review".into()),
                fixed: value.clone(),
                tail: value.clone(),
                tools: vec![Tool {
                    name: "read".into(),
                    about: value.clone(),
                    schema: Json("{}".into()),
                }],
                shape: None,
                grant: grant(),
                parent: None,
            };
            block(s.record(Entry::Opened(Box::new(opening)))).unwrap();
            let before = fs::read(&file.0).unwrap();
            for rejected in [
                question(value.clone()),
                question(format!(r#"{{"text":"{marker}\tβπ"}}"#)),
                Entry::Withdrawn {
                    source: SourceRef {
                        id: value.clone(),
                        revision: 1,
                    },
                },
                Entry::ChildStarted(ChildStarted {
                    call_id: "child".into(),
                    child: SessionKey {
                        name: value.clone(),
                        ..key.clone()
                    },
                    grant: grant(),
                    carry: None,
                }),
            ] {
                assert_eq!(
                    block(s.record(rejected)),
                    Err(StoreError::Damaged { seq: 2 })
                );
            }
            assert_eq!(fs::read(&file.0).unwrap(), before);
            let mut blocks = vec![Block::Text(value.clone())];
            blocks.extend(["late", "now", "child"].map(|id| Block::Call {
                id: id.into(),
                item_id: None,
                tool: "read".into(),
                args: Json("{}".into()),
            }));
            block(s.record_batch(vec![
                words(1, &value),
                Entry::Placed(MessageId(1)),
                Entry::Loop(events::Event::Go),
                Entry::Note(value.clone(), note.clone()),
                Entry::PlugFailed {
                    plug: value.clone(),
                    outlet: value.clone(),
                    why: value.clone(),
                },
                Entry::Used(Box::new(Receipt {
                    request: 1,
                    attempt: 1,
                    model: value.clone(),
                    actual_model: Some(value.clone()),
                    format,
                    sent_ms: 0,
                    first_piece_ms: None,
                    ended_ms: 1,
                    plain: None,
                    read: None,
                    written: None,
                    output: None,
                    cost_usd: None,
                    http_status: None,
                    retry_after_ms: None,
                    account: Some(value.clone()),
                    front_len: 0,
                    front: [0; 32],
                    reset: None,
                    rejected: false,
                    miss_reason: Some(value.clone()),
                })),
                Entry::Answer {
                    request: 1,
                    attempt: 1,
                    answer: Answer {
                        blocks,
                        end: Some(Stop::Calls),
                        native_stop: Some(value.clone()),
                    },
                },
                question("{}".into()),
                Entry::Pending { id: "late".into() },
                Entry::ToolResult {
                    id: "now".into(),
                    text: format!("{value} azure"),
                    how: How::Cut,
                    view: 0..usize::MAX,
                },
                Entry::ChildStarted(ChildStarted {
                    call_id: "child".into(),
                    child: SessionKey {
                        name: "child".into(),
                        ..key
                    },
                    grant: grant(),
                    carry: None,
                }),
                Entry::ChildSettled(ChildSettled {
                    call_id: "child".into(),
                    how: ChildHow::Done,
                    result: value.clone(),
                }),
                Entry::QuestionClosed { id, yes: false },
                Entry::LateTool {
                    id: "late".into(),
                    text: value.clone(),
                    view: 0..usize::MAX,
                    how: How::Blocked,
                },
                Entry::Retrying {
                    after_ms: 0,
                    reason: value.clone(),
                },
                Entry::RebuildProgress {
                    target: 3,
                    upto: 2,
                    summary: value.clone(),
                    from: vec![],
                },
                Entry::Withdrawn {
                    source: SourceRef {
                        id: "unused".into(),
                        revision: 1,
                    },
                },
                Entry::ModelChanged {
                    model: "model-a".into(),
                    format,
                    effort: "high".into(),
                    thinking: None,
                    reason: value.clone(),
                },
                Entry::Shortened(Shortened {
                    cut: 3,
                    summary: value.clone(),
                    notes: vec![note],
                    reason: value.clone(),
                    views: vec![],
                    anchors: Anchors::default(),
                    from: vec![],
                }),
                Entry::Ended {
                    why: value.clone(),
                    answer: Some(value.clone()),
                },
            ]))
            .unwrap();
            block(s.note(&value)).unwrap();
            drop(s);
            let s = file.open();
            let items = s.items().unwrap();
            assert_eq!(items.len(), 21);
            assert!(!format!("{items:?}").contains(&marker));
            let disk = fs::read_to_string(&file.0).unwrap();
            assert!(!disk.contains(&marker) && !disk.contains("azure"));
            for history in [&items[..18], items] {
                let (_, request, _) = replay(s.key(), history).unwrap();
                let bytes = String::from_utf8(render(format, &request).bytes).unwrap();
                assert!(bytes.contains("visible «redacted-secret»"));
                assert!(!bytes.contains(&marker) && !bytes.contains("azure"));
            }
        }
    }
}

#[test]
fn folded_diagnostic_never_stores_the_hidden_value() {
    let file = Journal::new("folded");
    let mut s = start(&file, Format::Messages).with_hidden(vec!["violet meadow".into()]);
    block(s.record(Entry::PlugFailed {
        plug: "source".into(),
        outlet: "words.heard".into(),
        why: "violet\nmeadow".into(),
    }))
    .unwrap();
    assert!(
        !fs::read_to_string(&file.0)
            .unwrap()
            .contains("violet meadow")
    );
    drop(s);
    assert!(
        matches!(&file.open().items().unwrap().last().unwrap().event,
        Entry::PlugFailed{why,..} if why=="«redacted-secret»")
    );
}

#[test]
fn overlapping_output_is_masked_on_disk_and_both_wires() {
    let cases: &[(&str, &[&str])] = &[
        ("abcdefghijKLMN", &["abcdefghij", "hijKLMNOP"]),
        ("abcdefghij", &["abcdefghij", "fghijXYZ"]),
        ("abcdefghij", &["abcdefgh", "efghij", "ghijXYZ"]),
        ("abcdefghijklmnop", &["abcdefgh", "efghijkl", "ijklmnopqr"]),
        ("가나다라마바🔑ζηθ", &["가나다라마바🔑", "바🔑ζηθ끝"]),
        ("abcdefghij", &["abcd", "abcdefghij"]),
        ("abcdefghij", &["abcdef", "ghijklmn"]),
    ];
    let mut failures = vec![];
    for (index, (text, hidden)) in cases.iter().enumerate() {
        let mut values: Vec<_> = hidden.iter().map(|s| s.to_string()).collect();
        for _ in 0..2 {
            for format in [Format::Messages, Format::Responses] {
                for how in [How::Cut, How::Unknown] {
                    if !masked_run(text, &values, format, how) {
                        failures.push((index, format, how));
                    }
                }
            }
            values.reverse();
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
}

#[test]
fn seeded_overlaps_leave_no_four_character_fragment() {
    let mut seed = 0x05ee_d166_u64;
    let mut draw = |n: usize| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        (seed >> 32) as usize % n
    };
    // Build a connected chain of covered positions, then interrupt the last value.
    for i in 0..64 {
        let text: String = (0..32).map(|_| char::from(b'A' + draw(26) as u8)).collect();
        let end = 20 + draw(9);
        let mut covered = 6 + draw(6);
        let mut values = vec![text[..covered].to_owned()];
        while end - covered > 8 {
            let start = draw(covered + 1);
            covered += 1 + draw(5);
            values.push(text[start..covered].to_owned());
        }
        let start = draw(covered.min(end - 4) + 1);
        values.push(text[start..].to_owned());
        for format in [Format::Messages, Format::Responses] {
            assert!(
                masked_run(&text[..end], &values, format, How::Cut),
                "case {i} {format:?}"
            );
        }
    }
}

fn masked_run(text: &str, hidden: &[String], format: Format, how: How) -> bool {
    let file = Journal::new(&format!("overlap-{:?}", std::thread::current().id()));
    let mut session = start(&file, format).with_hidden(hidden.to_vec());
    block(session.record_batch(vec![
        Entry::Answer {
            request: 1,
            attempt: 1,
            answer: Answer {
                blocks: vec![Block::Call {
                    id: "call".into(),
                    item_id: None,
                    tool: "read".into(),
                    args: Json("{}".into()),
                }],
                end: Some(Stop::Calls),
                native_stop: None,
            },
        },
        Entry::ToolResult {
            id: "call".into(),
            text: format!("safe |{text}"),
            how,
            view: 0..usize::MAX,
        },
    ]))
    .unwrap();
    drop(session);
    let session = file.open();
    let items = session.items().unwrap();
    let (_, request, _) = replay(session.key(), items).unwrap();
    let wire = String::from_utf8(render(format, &request).bytes).unwrap();
    let disk = fs::read_to_string(&file.0).unwrap();
    let expected = "safe |«redacted-secret»";
    let chars: Vec<_> = text.chars().collect();
    // Check the output field itself. A checksum can coincidentally contain "abcd".
    [disk, wire].iter().all(|s| {
        let Some((_, tail)) = s.split_once("safe |") else {
            return false;
        };
        let shown = tail.split('\\').next().unwrap();
        chars
            .windows(4)
            .all(|w| !shown.contains(&w.iter().collect::<String>()))
            && shown == "«redacted-secret»"
    }) && matches!(&items[4].event,Entry::ToolResult{text,..} if text.split_once('\n').unwrap().0==expected)
}

#[test]
fn interrupted_output_is_safe_at_every_character_boundary() {
    let hidden = "ab日πfixture";
    for format in [Format::Responses, Format::Messages] {
        for (count, end) in hidden
            .char_indices()
            .map(|(i, _)| i)
            .chain([hidden.len()])
            .enumerate()
        {
            for how in [How::Done, How::Cut, How::Unknown] {
                let file = Journal::new("interruption");
                let mut session =
                    start(&file, format).with_hidden(vec![hidden.into(), hidden[1..].into()]);
                let suffix = &hidden[..end];
                let output = format!("prefix {suffix}");
                let status = match how {
                    How::Cut => "\n[tool stopped]",
                    How::Unknown => "\n[tool outcome unknown]",
                    _ => "",
                };
                let expected = if (count >= 4 && how != How::Done) || end == hidden.len() {
                    "«redacted-secret»"
                } else {
                    suffix
                };
                block(session.record_batch(vec![
                    Entry::Answer {
                        request: 1,
                        attempt: 1,
                        answer: Answer {
                            blocks: vec![Block::Call {
                                id: "call".into(),
                                item_id: None,
                                tool: "read".into(),
                                args: Json("{}".into()),
                            }],
                            end: Some(Stop::Calls),
                            native_stop: None,
                        },
                    },
                    Entry::ToolResult {
                        id: "call".into(),
                        text: output,
                        how,
                        view: 0..usize::MAX,
                    },
                ]))
                .unwrap();
                drop(session);
                let reopened = file.open();
                let items = reopened.items().unwrap();
                let (_, request, _) = replay(reopened.key(), items).unwrap();
                let expected = format!("prefix {expected}{status}");
                assert!(
                    matches!(&items[4].event,Entry::ToolResult{text,..} if text==&expected),
                    "{count} {how:?}"
                );
                assert!(
                    matches!(&request.messages[2].blocks[..],[Block::Result{text,..}] if text==&expected)
                );
                let wire = render(format, &request);
                if count >= 4 && how != How::Done {
                    assert!(!fs::read_to_string(&file.0).unwrap().contains(suffix));
                    assert!(!std::str::from_utf8(&wire.bytes).unwrap().contains(suffix));
                }
            }
        }
    }
}

#[test]
fn duplicate_child_settlement_never_reaches_disk_even_after_reopen() {
    let file = Journal::new("child");
    let mut session = start(&file, Format::Messages);
    let call_id = "child-call".to_owned();
    let child = SessionKey {
        owner: session.key().owner.clone(),
        name: "child".into(),
    };
    block(session.record(Entry::Answer {
        request: 1,
        attempt: 1,
        answer: Answer {
            blocks: vec![Block::Call {
                id: call_id.clone(),
                item_id: None,
                tool: "delegate".into(),
                args: Json("{}".into()),
            }],
            end: Some(Stop::Calls),
            native_stop: Some("tool_use".into()),
        },
    }))
    .unwrap();
    block(session.record(Entry::ChildStarted(ChildStarted {
        call_id: call_id.clone(),
        child,
        grant: grant(),
        carry: None,
    })))
    .unwrap();
    let settled = Entry::ChildSettled(ChildSettled {
        call_id,
        how: ChildHow::Done,
        result: "completed".into(),
    });
    block(session.record(settled.clone())).unwrap();
    let committed = fs::read(&file.0).unwrap();
    let reject = |session: &mut Session<FileStore>| {
        assert_eq!(
            block(session.record(settled.clone())),
            Err(StoreError::Damaged { seq: 7 })
        );
        assert_eq!(fs::read(&file.0).unwrap(), committed);
        let items = session.items().unwrap();
        assert_eq!(items.len(), 6);
        assert_eq!(items[5].event, settled);
    };
    reject(&mut session);
    drop(session);
    let mut reopened = file.open();
    reject(&mut reopened);
    assert_eq!(
        block(reopened.record(words(2, "Continue."))).unwrap().seq,
        7
    );
}
