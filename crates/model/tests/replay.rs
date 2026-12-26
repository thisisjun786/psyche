// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use psyche_model::replay::{private_request, replay};
use psyche_model::wire::{affinity, wire};
use psyche_types::*;

fn key(name: &str) -> SessionKey {
    SessionKey {
        owner: Owner::new("desk", "reader", "agent").unwrap(),
        name: name.into(),
    }
}

fn limits() -> Limits {
    Limits {
        turns: 4,
        retries: 2,
        deaths: 1,
        all_deaths: 1,
        ms: 1000,
    }
}

fn push(items: &mut Vec<Item>, event: Entry) {
    items.push(Item {
        revision: 1,
        at: At(10),
        seq: items.len() as u64 + 1,
        run: RunId(3),
        event,
    });
}

fn journal() -> Vec<Item> {
    let mut items = vec![];
    push(
        &mut items,
        Entry::Opened(Box::new(Opening {
            affinity: key("parent"),
            format: Format::Responses,
            model: "old".into(),
            effort: "high".into(),
            thinking: None,
            max_output: 128,
            lane: Lane("chat".into()),
            fixed: "fixed".into(),
            tail: "session".into(),
            tools: vec![Tool {
                name: "read".into(),
                about: "read files".into(),
                schema: Json("{}".into()),
            }],
            shape: None,
            grant: ChildGrant {
                tools: vec![],
                folder: ".".into(),
                limits: limits(),
            },
            parent: None,
        })),
    );
    items
}

fn words(s: &str) -> Entry {
    Entry::Words(Message {
        id: MessageId(1),
        delivery: Delivery::Immediate,
        text: s.into(),
    })
}
fn source(id: &str) -> SourceRef {
    SourceRef {
        id: id.into(),
        revision: 2,
    }
}
fn note(s: &str) -> Note {
    Note {
        text: s.into(),
        from: vec![source(s)],
        seen: Seen::ModelOnly,
    }
}
fn withdraw(s: &str) -> Entry {
    Entry::Withdrawn { source: s.into() }
}
fn text(s: &str) -> Block {
    Block::Text(s.into())
}
fn answer(blocks: Vec<Block>, end: Option<Stop>) -> Entry {
    Entry::Answer {
        request: 1,
        attempt: 1,
        answer: Answer {
            blocks,
            end,
            native_stop: None,
        },
    }
}
fn call(id: &str) -> Block {
    Block::Call {
        id: id.into(),
        item_id: Some(format!("item-{id}")),
        tool: "read".into(),
        args: Json(r#"{ "z":1e3, "a":1.0 }"#.into()),
    }
}
fn result(id: &str) -> Entry {
    Entry::ToolResult {
        id: id.into(),
        text: "output".into(),
        how: How::Done,
        view: 0..6,
    }
}
fn used() -> Entry {
    Entry::Used(Box::new(Receipt {
        request: 1,
        attempt: 1,
        model: "old".into(),
        format: Format::Responses,
        sent_ms: 1,
        first_piece_ms: None,
        ended_ms: 2,
        plain: None,
        read: None,
        written: None,
        output: None,
        actual_model: None,
        account: None,
        front_len: 0,
        front: [0; 32],
        reset: None,
        miss_reason: None,
    }))
}
fn shorten(cut: u64) -> Shortened {
    Shortened {
        cut,
        summary: "  recorded summary\n".into(),
        from: vec![source("memory")],
        notes: vec![note("aside")],
        anchors: Anchors::default(),
        reason: "limit".into(),
    }
}
fn projected(items: &[Item]) -> (Request, Option<Reset>) {
    let (_, request, reset) = replay(&key("fork"), items).unwrap();
    (request, reset)
}

#[test]
fn fork_replays_exact_opening_and_receipts_seal_messages() {
    let mut items = journal();
    push(&mut items, Entry::Note("fixture".into(), note("opening")));
    push(&mut items, words("question"));
    push(&mut items, Entry::Note("fixture".into(), note("heard")));
    let (before, reset) = projected(&items);
    assert_eq!(reset, None);
    assert_eq!(before.affinity, Affinity::Session(key("parent")));
    assert_eq!(before, replay(&key("parent"), &items).unwrap().1);
    assert_eq!(
        before.instructions,
        Instructions {
            fixed: "fixed".into(),
            session: "session".into()
        }
    );
    assert_eq!(before.tools[0].name, "read");
    assert_eq!(
        before.messages[0].blocks,
        [text("opening"), text("question"), text("heard")]
    );
    for end in [None, Some(Stop::CutOff), Some(Stop::Refused)] {
        push(&mut items, answer(vec![call("partial")], end));
        push(&mut items, used());
        assert_eq!(projected(&items).0, before);
    }
    push(&mut items, Entry::Note("fixture".into(), note("new")));
    let after = projected(&items).0;
    for format in [Format::Messages, Format::Responses] {
        let encode = |r: &Request| wire(r, format, &affinity(r, b"salt")).unwrap();
        assert!(encode(&before).is_continued_by(&encode(&after)));
    }
}

#[test]
fn results_must_finish_in_call_order_before_notes_and_words() {
    let mut items = journal();
    push(&mut items, words("go"));
    push(
        &mut items,
        answer(vec![call("z"), call("a")], Some(Stop::Calls)),
    );
    assert!(matches!(
        replay(&key("parent"), &items),
        Err(ModelError::Later { .. })
    ));
    for invalid in [
        result("a"),
        result("unknown"),
        words("too soon"),
        Entry::Note("fixture".into(), note("too soon")),
    ] {
        let mut broken = items.clone();
        push(&mut broken, invalid);
        assert!(matches!(
            replay(&key("parent"), &broken),
            Err(ModelError::Fatal(_))
        ));
    }
    push(&mut items, result("z"));
    push(&mut items, result("a"));
    push(&mut items, Entry::Note("fixture".into(), note("after")));
    push(&mut items, words("queued"));
    let (r, _) = projected(&items);
    assert_eq!(r.messages[1].blocks, [call("z"), call("a")]);
    assert!(
        matches!(&r.messages[2].blocks[..],[Block::Result{id:first,..},Block::Result{id:second,..},Block::Text(note)] if first=="z" && second=="a" && note=="after")
    );
    assert_eq!(r.messages[3].blocks, [text("queued")]);
    push(&mut items, result("a"));
    assert!(replay(&key("fork"), &items).is_err());
}

#[test]
fn cut_replaces_only_the_recorded_prefix_and_withdrawal_restores_originals() {
    let mut items = journal();
    push(&mut items, Entry::Note("fixture".into(), note("memory")));
    push(&mut items, words("original"));
    push(
        &mut items,
        answer(vec![text("original answer")], Some(Stop::Done)),
    );
    push(&mut items, words("tail"));
    push(&mut items, Entry::Shortened(shorten(4)));
    let (r, reset) = projected(&items);
    assert_eq!(reset, Some(Reset::Shortened));
    assert_eq!(
        r.messages[0].blocks,
        [text("  recorded summary\n"), text("aside")]
    );
    assert_eq!(r.messages[1].blocks, [text("tail")]);
    push(&mut items, used());
    push(&mut items, withdraw("unrelated"));
    assert_eq!(projected(&items), (r, None));
    push(&mut items, withdraw("aside"));
    let (r, reset) = projected(&items);
    assert_eq!(reset, Some(Reset::Withdrawn));
    assert_eq!(r.messages[0].blocks, [text("  recorded summary\n")]);
    push(&mut items, used());
    push(&mut items, withdraw("memory"));
    let (r, reset) = projected(&items);
    assert_eq!(reset, Some(Reset::Withdrawn));
    assert_eq!(r.messages.len(), 3);
    assert_eq!(r.messages[0].blocks, [text("original")]);
    assert_eq!(r.messages[1].blocks, [text("original answer")]);
    assert_eq!(r.messages[2].blocks, [text("tail")]);
    push(&mut items, used());
    push(&mut items, withdraw("memory"));
    push(&mut items, Entry::Note("fixture".into(), note("memory")));
    assert_eq!(projected(&items), (r, None));
}

#[test]
fn partial_group_at_cut_preserves_the_assistant_and_every_result() {
    let mut items = journal();
    push(&mut items, words("before"));
    push(
        &mut items,
        answer(vec![call("a"), call("b")], Some(Stop::Calls)),
    );
    push(
        &mut items,
        Entry::ChildSettled(ChildSettled {
            call_id: "a".into(),
            how: ChildHow::Unknown,
            result: "outcome unknown".into(),
        }),
    );
    push(
        &mut items,
        Entry::Question {
            id: QuestionId(42),
            call_id: "b".into(),
            call: Call {
                act: Act {
                    id: 2,
                    rev: 1,
                    kind: Kind::Read,
                },
                tool: "read".into(),
                args: "{}".into(),
            },
        },
    );
    push(
        &mut items,
        Entry::QuestionClosed {
            id: QuestionId(42),
            yes: true,
        },
    );
    push(&mut items, result("b"));
    let mut summary = shorten(5);
    summary.anchors.open_calls.push("b".into());
    summary.anchors.unanswered_questions.push(42);
    push(&mut items, Entry::Shortened(summary.clone()));
    let r = projected(&items).0;
    assert_eq!(r.messages[1].blocks, [call("a"), call("b")]);
    assert_eq!(r.messages[2].blocks.len(), 2);
    assert_eq!(
        r.messages[2].blocks[0],
        Block::Result {
            id: "a".into(),
            text: "outcome unknown".into(),
            error: true
        }
    );
    items.pop();
    summary.anchors.open_calls.clear();
    push(&mut items, Entry::Shortened(summary));
    assert!(replay(&key("fork"), &items).is_err());
    items.pop();
    let mut summary = shorten(7);
    summary.anchors.unknown_outcomes.push("a".into());
    push(&mut items, Entry::Shortened(summary));
    assert_eq!(projected(&items).0, r);
}

#[test]
fn child_settlement_occupies_one_ordered_tool_result_slot() {
    for how in [
        ChildHow::Done,
        ChildHow::Failed,
        ChildHow::Blocked,
        ChildHow::Cut,
        ChildHow::Unknown,
    ] {
        let mut items = journal();
        push(&mut items, words("go"));
        push(
            &mut items,
            answer(vec![call("a"), call("child")], Some(Stop::Calls)),
        );
        let settled = Entry::ChildSettled(ChildSettled {
            call_id: "child".into(),
            how,
            result: "child answer".into(),
        });
        push(&mut items, settled.clone());
        assert!(matches!(
            replay(&key("fork"), &items),
            Err(ModelError::Fatal(_))
        ));
        items.pop();
        push(&mut items, result("a"));
        push(&mut items, settled);
        let r = projected(&items).0;
        assert_eq!(
            r.messages[2].blocks[1],
            Block::Result {
                id: "child".into(),
                text: "child answer".into(),
                error: how != ChildHow::Done
            }
        );
        push(&mut items, result("child"));
        assert!(replay(&key("fork"), &items).is_err());
    }
}

#[test]
fn changing_models_and_back_cannot_restore_private_items() {
    let mut items = journal();
    push(&mut items, words("question"));
    let opaque = |s: &str| Block::Opaque {
        provider: Format::Responses.name().into(),
        model: "old".into(),
        raw: Json(s.into()),
    };
    push(
        &mut items,
        answer(
            vec![
                opaque(r#"{"type":"reasoning","encrypted_content":"private"}"#),
                opaque(
                    r#"{"type":"message","role":"assistant","content":[{"type":"output_text","text":"visible"}]}"#,
                ),
                call("tool"),
            ],
            Some(Stop::Calls),
        ),
    );
    push(&mut items, result("tool"));
    for (format, model) in [(Format::Messages, "new"), (Format::Responses, "old")] {
        let thinking = (format == Format::Messages).then(|| Json(r#"{"type":"adaptive"}"#.into()));
        push(
            &mut items,
            Entry::ModelChanged {
                format,
                model: model.into(),
                effort: "low".into(),
                thinking: thinking.clone(),
                reason: "switch".into(),
            },
        );
        let (actual, r, reset) = replay(&key("parent"), &items).unwrap();
        assert_eq!(actual, format);
        assert_eq!(r.model, model);
        assert_eq!(r.effort, "low");
        assert_eq!(r.thinking, thinking);
        assert_eq!(reset, Some(Reset::ModelChanged));
        assert!(
            matches!(&r.messages[1].blocks[..],[Block::Text(t),Block::Call{id,item_id:None,..}] if t=="visible" && id=="tool")
        );
        push(&mut items, used());
        assert_eq!(projected(&items), (r, None));
    }
}

#[test]
fn private_input_is_separate_from_both_lane_keys() {
    let mut run = Private {
        looks: vec![],
        owner: key("parent").owner,
        label: "job".into(),
        lane: Lane("summaries".into()),
        model: "m".into(),
        effort: "high".into(),
        instructions: "task".into(),
        input: "first".into(),
        shape: Shape {
            name: "reply".into(),
            schema: Json("{}".into()),
            tries: 2,
        },
        urgency: Urgency::Idle,
        limits: limits(),
    };
    let first = private_request(&run, 256);
    run.input = "second".into();
    let second = private_request(&run, 256);
    assert_eq!(first.affinity, Affinity::Lane(run.lane.clone()));
    assert_eq!(first.lane, run.lane);
    assert_eq!(first.tools, vec![]);
    assert_eq!(first.shape, Some(run.shape));
    assert_eq!(first.instructions.fixed, "task");
    assert_eq!(second.messages[0].blocks, [text("second")]);
    assert_eq!(affinity(&first, b"salt"), affinity(&second, b"salt"));
    assert_eq!(
        psyche_model::wire::cache_key(&first),
        psyche_model::wire::cache_key(&second)
    );
}
