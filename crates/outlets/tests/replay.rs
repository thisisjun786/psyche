// SPDX-License-Identifier: AGPL-3.0-only
use psys_outlets::replay::{private_request, replay};
use psys_outlets::wire::{affinity, wire};
use psys_types::*;
use serde_json::{Value, json};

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

fn arrive(items: &mut Vec<Item>, s: &str) -> MessageId {
    let id = MessageId(items.len() as u64);
    push(
        items,
        Entry::Words(Message {
            id,
            delivery: Delivery::Immediate,
            text: s.into(),
            files: vec![],
            speaker: None,
        }),
    );
    id
}
fn words(items: &mut Vec<Item>, s: &str) {
    let id = arrive(items, s);
    push(items, Entry::Placed(id));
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
    Entry::Withdrawn { source: source(s) }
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
        from: vec![],
        gaps: Vec::new(),
        repeats: Vec::new(),
        files: Vec::new(),
    }
}
fn question(call_id: &str) -> Entry {
    Entry::Question {
        why: QuestionWhy::Permission,
        id: QuestionId(42),
        call_id: call_id.into(),
        call: Call {
            act: Act {
                id: 2,
                rev: 1,
                kind: Kind::Read,
            },
            tool: "read".into(),
            args: "{}".into(),
        },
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
        rejected: false,
        miss_reason: None,
        cost_usd: None,
        http_status: None,
        retry_after_ms: None,
        route: None,
    }))
}
fn shorten(cut: u64) -> Shortened {
    Shortened {
        views: vec![],
        cut,
        summary: "  recorded summary\n".into(),
        from: vec![source("memory")],
        notes: vec![note("aside")],
        anchors: Anchors::default(),
        reason: "limit".into(),
        marked: false,
    }
}
fn projected(items: &[Item]) -> (Request, Option<Reset>) {
    let (_, request, reset) = replay(&key("fork"), items).unwrap();
    (request, reset)
}

// Include every transmitted byte before the conversation, even cache controls.
fn sent_prefix(wire: &Wire, format: Format) -> &str {
    let boundary = match format {
        Format::Messages => r#","messages":["#,
        Format::Responses => r#","input":["#,
    };
    let sent = std::str::from_utf8(&wire.bytes).unwrap();
    &sent[..sent.find(boundary).unwrap() + boundary.len()]
}

fn harness_journal(format: Format, name: &str) -> Vec<Item> {
    let mut items = journal();
    let Entry::Opened(open) = &mut items[0].event else {
        unreachable!()
    };
    open.format = format;
    open.fixed = "shared workflow".into();
    open.tools.push(Tool {
        name: "list".into(),
        about: "list files".into(),
        schema: Json(r#"{"type":"object"}"#.into()),
    });
    if name == "worker" {
        open.grant.tools = vec!["read".into(), "list".into()];
        open.parent = Some(ChildFirst {
            parent: key("parent"),
            call_id: "delegate".into(),
            grant: open.grant.clone(),
        });
        open.affinity = key(name);
        open.fixed = "shared worker kit".into();
        open.tail.clear();
    }
    words(&mut items, "inspect");
    items
}

fn send_turn(items: &mut Vec<Item>, name: &str, number: u64) -> (Wire, String) {
    use psys_outlets::replay::previous;
    use psys_outlets::usage::{Attempt, receipt_after};
    use psys_outlets::wire::{cache_key, wire_after};

    let (format, request, reset) = replay(&key(name), items).unwrap();
    assert_eq!(reset, None);
    let prior = previous(items, RunId(3), number);
    let account = affinity(&request, b"installation");
    let encode = |r: &Request| wire_after(r, format, &account, prior).unwrap();
    let sent = encode(&request);
    let cache = cache_key(&request);
    let prefix = sent_prefix(&sent, format);
    assert!(prefix.contains(&request.instructions.fixed));
    assert!(prefix.contains(&request.instructions.session));

    let mut reversed = request.clone();
    reversed.tools.reverse();
    assert_eq!(sent.bytes, encode(&reversed).bytes);
    assert_eq!(cache, cache_key(&reversed));

    let mut fixed = request.clone();
    fixed.instructions.fixed.push('x');
    let mut schema = request.clone();
    schema.tools[0].schema.0.push(' ');
    for changed in [fixed, schema] {
        let control = encode(&changed);
        let changed_prefix = sent_prefix(&control, format);
        assert_ne!(prefix, changed_prefix);
        // A changed prompt_cache_key alone could hide a dropped field in Responses.
        assert!(changed_prefix.contains(&changed.instructions.fixed));
        assert!(changed_prefix.contains(&changed.tools[0].schema.0));
        assert_ne!(cache, cache_key(&changed));
    }

    let used = receipt_after(
        Attempt {
            rejected: false,
            request: number,
            attempt: 1,
            model: &request.model,
            format,
            sent_ms: number,
            first_piece_ms: None,
            ended_ms: number + 1,
            reset,
        },
        &sent,
        Usage::default(),
        prior,
    );
    push(items, Entry::Used(Box::new(used)));
    (sent, cache)
}

const SKILL: &str = "requested skill body";

fn check_turn(
    items: &mut Vec<Item>,
    name: &str,
    format: Format,
    number: u64,
    notes: &[&str],
    previous_note: Option<&str>,
) -> (String, String) {
    for entry in notes {
        push(items, Entry::Note("context".into(), note(entry)));
    }
    let (sent, cache) = send_turn(items, name, number);
    let prefix = sent_prefix(&sent, format);
    assert!(!prefix.contains(SKILL));
    let tail = std::str::from_utf8(&sent.bytes[prefix.len()..]).unwrap();
    assert_eq!(tail.matches(SKILL).count(), usize::from(number >= 2));

    let body: serde_json::Value = serde_json::from_slice(&sent.bytes).unwrap();
    let framed = "<<<TOOL_OUTPUT_DATA_ONLY>>>\noutput\n<<<END_TOOL_OUTPUT_DATA_ONLY>>>";
    let messages = match format {
        Format::Messages => {
            let messages = body["messages"].as_array().unwrap();
            // The moving breakpoint must follow the previous turn's last note.
            let marked: Vec<_> = messages
                .iter()
                .flat_map(|m| m["content"].as_array().unwrap())
                .filter(|block| block["cache_control"]["type"] == "ephemeral")
                .map(|block| block["text"].as_str().unwrap())
                .collect();
            assert_eq!(marked, previous_note.as_slice());
            if number >= 2 {
                assert_eq!(messages[1]["content"][0]["type"], "tool_use");
                assert_eq!(messages[2]["content"][0]["type"], "tool_result");
                assert_eq!(messages[2]["content"][0]["content"], framed);
            }
            messages
        }
        Format::Responses => {
            assert_eq!(body["prompt_cache_key"], cache);
            let input = body["input"].as_array().unwrap();
            if number >= 2 {
                assert_eq!(input[1]["type"], "function_call");
                assert_eq!(input[2]["type"], "function_call_output");
                assert_eq!(input[2]["output"], framed);
            }
            input
        }
    };
    let latest: Vec<_> = messages.last().unwrap()["content"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|block| block["text"].as_str())
        .collect();
    assert!(latest.ends_with(notes));
    (prefix.to_owned(), cache)
}

#[test]
fn session_and_worker_notes_preserve_the_sent_prefix_and_cache_key() {
    for format in [Format::Messages, Format::Responses] {
        for name in ["parent", "worker"] {
            let mut items = harness_journal(format, name);
            let mut previous_note = None;
            let mut baseline = None;
            let turns: [&[&str]; 3] = [
                &["mode default", "path /a", "recall one"],
                &["mode plan", "path /b", "pending question", SKILL],
                &["mode default", "path /c", "recall two"],
            ];
            for (number, notes) in (1..).zip(turns) {
                if number == 2 {
                    push(&mut items, answer(vec![call("lookup")], Some(Stop::Calls)));
                    push(&mut items, result("lookup"));
                }
                let current = check_turn(&mut items, name, format, number, notes, previous_note);
                if let Some(first) = &baseline {
                    assert_eq!(first, &current, "{name} {format:?} turn {number}");
                } else {
                    baseline = Some(current);
                }
                previous_note = notes.last().copied();
            }
        }
    }
}

#[test]
fn ready_seals_words_even_when_power_fails_before_the_receipt() {
    use events::Event;
    let mut items = journal();
    words(&mut items, "first");
    push(&mut items, Entry::Loop(Event::Ready { attempt: 1 }));
    let sent = projected(&items).0;
    push(&mut items, Entry::Loop(Event::PowerOn));
    push(&mut items, Entry::Note("context".into(), note("new")));
    push(&mut items, Entry::Loop(Event::Ready { attempt: 2 }));
    let (next, reset) = projected(&items);
    assert_eq!(reset, None);
    for format in [Format::Messages, Format::Responses] {
        let encode =
            |request: &Request| wire(request, format, &affinity(request, b"salt")).unwrap();
        assert!(encode(&sent).is_continued_by(&encode(&next)), "{format:?}");
    }
    assert_eq!(next.messages[1].blocks, [text("new")]);
}

#[test]
fn ready_preserves_prior_messages_across_random_arrivals_and_interruptions() {
    use events::Event;
    for seed in 1..=3000u64 {
        let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let mut roll = |n: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 11) % n
        };
        let mut items = journal();
        words(&mut items, "start");
        let mut earlier = Vec::new();
        let mut pending = Vec::new();
        let mut arrivals = std::collections::VecDeque::new();
        for attempt in 1..=8 {
            push(&mut items, Entry::Loop(Event::Ready { attempt }));
            let (request, reset) = projected(&items);
            assert_eq!(reset, None);
            assert!(
                request.messages.starts_with(&earlier),
                "seed {seed}, attempt {attempt}"
            );
            earlier = request.messages;
            if roll(2) == 0 {
                arrivals.push_back(arrive(&mut items, "queued"));
            }
            let receipt = roll(3) == 0;
            if receipt {
                push(&mut items, used());
            }
            match roll(6) {
                0 => push(&mut items, Entry::Loop(Event::PowerOn)),
                1 => push(
                    &mut items,
                    Entry::Loop(Event::Failed {
                        attempt,
                        error: events::ModelError::Later,
                    }),
                ),
                2 => words(&mut items, "interrupt"),
                3 => {
                    push(&mut items, answer(vec![text("done")], Some(Stop::Done)));
                    if !receipt {
                        push(&mut items, used());
                    }
                    words(&mut items, "next");
                }
                _ => {
                    let id = format!("call-{attempt}");
                    push(
                        &mut items,
                        answer(vec![call(&id), call("last")], Some(Stop::Calls)),
                    );
                    if !receipt {
                        push(&mut items, used());
                    }
                    if roll(2) == 0 {
                        pending.push(id.clone());
                        push(&mut items, Entry::Pending { id });
                    } else {
                        push(&mut items, result(&id));
                    }
                    push(&mut items, result("last"));
                }
            }
            for _ in 0..roll(4) {
                match roll(4) {
                    0 => arrivals.push_back(arrive(&mut items, "arrived")),
                    1 => {
                        if let Some(id) = pending.pop() {
                            push(
                                &mut items,
                                Entry::LateTool {
                                    id,
                                    text: "late".into(),
                                    how: How::Done,
                                    view: 0..4,
                                    from: vec![],
                                    gaps: Vec::new(),
                                    repeats: Vec::new(),
                                    files: Vec::new(),
                                },
                            );
                        }
                    }
                    2 => push(&mut items, Entry::Note("context".into(), note("new"))),
                    _ => {
                        if let Some(id) = arrivals.pop_front() {
                            push(&mut items, Entry::Placed(id));
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn checkpoints_failures_and_other_revisions_leave_the_request_unchanged() {
    let mut items = journal();
    words(&mut items, "first");
    push(&mut items, Entry::Note("fixture".into(), note("memory")));
    let before = projected(&items);
    push(
        &mut items,
        Entry::RebuildProgress {
            target: 4,
            upto: 3,
            summary: "private".into(),
            from: vec![source("memory")],
        },
    );
    push(
        &mut items,
        Entry::PlugFailed {
            plug: "fixture".into(),
            outlet: "before".into(),
            why: "private".into(),
        },
    );
    push(
        &mut items,
        Entry::Withdrawn {
            source: SourceRef {
                revision: 1,
                ..source("memory")
            },
        },
    );
    assert_eq!(projected(&items), before);
    push(&mut items, withdraw("memory"));
    assert_eq!(projected(&items).0.messages[0].blocks, [text("first")]);
}

#[test]
fn fork_and_retry_recover_the_previous_mark_across_a_long_append() {
    use psys_outlets::replay::previous;
    use psys_outlets::usage::{Attempt, receipt};
    use psys_outlets::wire::wire_after;
    let mut items = journal();
    let Entry::Opened(opening) = &mut items[0].event else {
        unreachable!()
    };
    opening.format = Format::Messages;
    words(&mut items, "earlier");
    let (first, _) = projected(&items);
    let account = affinity(&first, b"installation");
    let before = wire(&first, Format::Messages, &account).unwrap();
    assert_eq!(before.marks.len(), 3);
    let used = |request, w: &Wire| {
        Entry::Used(Box::new(receipt(
            Attempt {
                rejected: false,
                request,
                attempt: 1,
                model: &first.model,
                format: Format::Messages,
                sent_ms: 1,
                first_piece_ms: None,
                ended_ms: 2,
                reset: None,
            },
            w,
            Usage::default(),
            None,
        )))
    };
    push(&mut items, used(1, &before));
    for n in 0..25 {
        words(&mut items, &format!("new {n}"));
    }
    let rebuild = |session: &str, journal: &[Item], run, number| {
        let (format, request, reset) = replay(&key(session), journal).unwrap();
        assert_eq!(reset, None);
        wire_after(
            &request,
            format,
            &affinity(&request, b"installation"),
            previous(journal, run, number),
        )
        .unwrap()
    };
    let next = rebuild("parent", &items, RunId(3), 2);
    assert_eq!(next.marks.len(), 4);
    assert!(before.is_continued_by(&next));
    let parsed: serde_json::Value = serde_json::from_slice(&next.bytes).unwrap();
    assert_eq!(
        parsed["messages"][0]["content"][0]["cache_control"]["type"],
        "ephemeral"
    );
    assert_eq!(next.bytes, rebuild("fork", &items, RunId(4), 1).bytes);
    push(&mut items, used(2, &next));
    assert_eq!(next.bytes, rebuild("parent", &items, RunId(3), 2).bytes);
}

#[test]
fn fork_replays_exact_opening_and_receipts_seal_messages() {
    let mut items = journal();
    push(&mut items, Entry::Note("fixture".into(), note("opening")));
    words(&mut items, "question");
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
    words(&mut items, "go");
    push(
        &mut items,
        answer(vec![call("z"), call("a")], Some(Stop::Calls)),
    );
    assert!(matches!(
        replay(&key("parent"), &items),
        Err(ModelError::Later { .. })
    ));
    let queued = arrive(&mut items, "queued");
    for invalid in [
        result("a"),
        result("unknown"),
        Entry::Placed(queued),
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
    assert_eq!(projected(&items).0.messages.len(), 3);
    push(&mut items, Entry::Placed(queued));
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
fn a_receipt_beside_the_conversation_never_changes_a_request() {
    let mut plain = journal();
    words(&mut plain, "go");
    push(
        &mut plain,
        answer(vec![call("z"), call("a")], Some(Stop::Calls)),
    );
    push(&mut plain, result("z"));
    let before = plain.len();
    push(&mut plain, result("a"));
    push(&mut plain, Entry::Note("fixture".into(), note("after")));
    push(&mut plain, Entry::Shortened(shorten(2)));
    // One between two results, and one while a cache reset is still unsent.
    let mut beside = plain.clone();
    let Entry::Used(mut receipt) = used() else {
        unreachable!()
    };
    receipt.request = Receipt::BESIDE;
    let mut item = plain[before].clone();
    item.event = Entry::Used(receipt);
    beside.insert(before, item.clone());
    beside.push(item);
    for (index, item) in beside.iter_mut().enumerate() {
        item.seq = index as u64 + 1;
    }
    let (expected, reset) = projected(&plain);
    assert!(reset.is_some());
    assert_eq!(projected(&beside), (expected, reset));
    assert!(psys_outlets::replay::previous(&beside, RunId(9), 1).is_none());
}

#[test]
fn arrival_is_invisible_and_placement_can_cross_a_cut() {
    let mut items = journal();
    words(&mut items, "first");
    let before = projected(&items);
    let id = arrive(&mut items, "second");
    assert_eq!(projected(&items), before);
    push(&mut items, Entry::Shortened(shorten(4)));
    push(&mut items, Entry::Placed(id));
    assert_eq!(projected(&items).0.messages[1].blocks, [text("second")]);
    push(&mut items, Entry::Placed(id));
    assert!(matches!(
        replay(&key("fork"), &items),
        Err(ModelError::Fatal(_))
    ));
}

#[test]
fn deferred_child_and_permission_append_messages_on_both_wires() {
    let mut items = journal();
    words(&mut items, "go");
    push(
        &mut items,
        answer(
            vec![call("child"), call("permission"), call("last")],
            Some(Stop::Calls),
        ),
    );
    push(&mut items, question("permission"));
    for id in ["child", "permission"] {
        push(&mut items, Entry::Pending { id: id.into() });
    }
    push(&mut items, result("last"));
    push(&mut items, Entry::Note("fixture".into(), note("after")));
    let before = projected(&items).0;
    for (i, id) in ["child", "permission"].into_iter().enumerate() {
        assert_eq!(
            before.messages[2].blocks[i],
            Block::Result {
                id: id.into(),
                text: PENDING_RESULT.into(),
                error: false,
            }
        );
    }
    assert_eq!(before.messages[2].blocks[3], text("after"));
    push(&mut items, used());
    push(
        &mut items,
        answer(vec![text("continuing")], Some(Stop::Done)),
    );
    push(
        &mut items,
        Entry::QuestionClosed {
            id: QuestionId(42),
            yes: false,
        },
    );
    push(
        &mut items,
        Entry::LateTool {
            id: "permission".into(),
            how: How::Blocked,
            text: "hidden denied hidden".into(),
            view: 7..13,
            from: vec![],
            gaps: Vec::new(),
            repeats: Vec::new(),
            files: Vec::new(),
        },
    );
    let middle = projected(&items).0;
    assert_eq!(
        middle.messages[4].blocks,
        [text("read (permission) Blocked\ndenied")]
    );
    push(
        &mut items,
        Entry::ChildSettled(ChildSettled {
            call_id: "child".into(),
            how: ChildHow::Done,
            result: "finished".into(),
        }),
    );
    let after = projected(&items).0;
    assert_eq!(
        after.messages[5].blocks,
        [text("read (child) Done\nfinished")]
    );
    for format in [Format::Messages, Format::Responses] {
        let encode = |r: &Request| wire(r, format, &affinity(r, b"salt")).unwrap();
        assert!(encode(&before).is_continued_by(&encode(&middle)));
        assert!(encode(&middle).is_continued_by(&encode(&after)));
    }
}

#[test]
fn unknown_tool_outcomes_are_required_at_the_cut_in_journal_order() {
    let mut items = journal();
    words(&mut items, "go");
    push(
        &mut items,
        answer(vec![call("later"), call("now")], Some(Stop::Calls)),
    );
    push(&mut items, Entry::Pending { id: "later".into() });
    push(
        &mut items,
        Entry::ToolResult {
            id: "now".into(),
            how: How::Unknown,
            text: "uncertain".into(),
            view: 0..9,
            from: vec![],
            gaps: Vec::new(),
            repeats: Vec::new(),
            files: Vec::new(),
        },
    );
    push(
        &mut items,
        Entry::LateTool {
            id: "later".into(),
            how: How::Unknown,
            text: "lost".into(),
            view: 0..4,
            from: vec![],
            gaps: Vec::new(),
            repeats: Vec::new(),
            files: Vec::new(),
        },
    );
    let mut summary = shorten(6);
    summary.anchors.open_calls.push("later".into());
    push(&mut items, Entry::Shortened(summary.clone()));
    assert!(matches!(
        replay(&key("fork"), &items),
        Err(ModelError::Fatal(_))
    ));
    items.pop();
    summary.anchors.unknown_outcomes.push("now".into());
    push(&mut items, Entry::Shortened(summary.clone()));
    let expected = projected(&items).0;
    assert_eq!(
        expected.messages[3].blocks,
        [text("read (later) Unknown\nlost")]
    );
    items.pop();
    summary.cut = 7;
    summary.anchors.open_calls.clear();
    push(&mut items, Entry::Shortened(summary.clone()));
    assert!(matches!(
        replay(&key("fork"), &items),
        Err(ModelError::Fatal(_))
    ));
    items.pop();
    summary.anchors.unknown_outcomes.push("later".into());
    push(&mut items, Entry::Shortened(summary));
    assert_eq!(projected(&items).0, expected);
}

#[test]
fn a_cut_keeps_the_call_that_is_unsettled_and_not_an_earlier_one_with_its_id() {
    let finished = |how, text: &str| Entry::ToolResult {
        id: "same".into(),
        how,
        text: text.into(),
        view: 0..text.len(),
        from: vec![],
        gaps: Vec::new(),
        repeats: Vec::new(),
        files: Vec::new(),
    };
    for (settled, how) in [(true, How::Unknown), (false, How::Done)] {
        let mut items = journal();
        words(&mut items, "go");
        let ask = answer(vec![call("same")], Some(Stop::Calls));
        push(&mut items, ask.clone());
        push(&mut items, finished(How::Done, "first copy"));
        push(&mut items, ask);
        if settled {
            push(&mut items, finished(how, "nobody knows"));
        } else {
            push(&mut items, Entry::Pending { id: "same".into() });
        }
        let mut summary = shorten(items.len() as u64);
        match settled {
            true => summary.anchors.unknown_outcomes.push("same".into()),
            false => summary.anchors.open_calls.push("same".into()),
        }
        push(&mut items, Entry::Shortened(summary));
        let sent = format!("{:?}", projected(&items).0.messages);
        assert!(!sent.contains("first copy"), "{sent}");
        assert_eq!(sent.contains("nobody knows"), settled, "{sent}");
        assert_eq!(sent.matches("Call {").count(), 1, "{sent}");
    }
}

#[test]
fn cut_replaces_only_the_recorded_prefix_and_withdrawal_restores_originals() {
    let mut items = journal();
    push(&mut items, Entry::Note("fixture".into(), note("memory")));
    words(&mut items, "original");
    push(
        &mut items,
        answer(vec![text("original answer")], Some(Stop::Done)),
    );
    words(&mut items, "tail");
    push(&mut items, Entry::Shortened(shorten(5)));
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
    words(&mut items, "before");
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
    push(&mut items, question("b"));
    push(
        &mut items,
        Entry::QuestionClosed {
            id: QuestionId(42),
            yes: true,
        },
    );
    push(&mut items, result("b"));
    let mut summary = shorten(6);
    summary.anchors.open_calls.push("b".into());
    summary.anchors.unanswered_questions.push(42);
    push(&mut items, Entry::Shortened(summary.clone()));
    assert!(matches!(
        replay(&key("fork"), &items),
        Err(ModelError::Fatal(_))
    ));
    items.pop();
    summary.anchors.unknown_outcomes.push("a".into());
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
    let mut summary = shorten(8);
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
        words(&mut items, "go");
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
    words(&mut items, "question");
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

fn private_run(effort: &str) -> Private {
    Private {
        attempt_ms: None,
        call: None,
        thinking: None,
        max_output: None,
        looks: vec![],
        files: vec![],
        owner: key("parent").owner,
        label: "job".into(),
        lane: Lane("summaries".into()),
        model: "m".into(),
        effort: effort.into(),
        instructions: "task".into(),
        input: "first".into(),
        shape: Shape {
            name: "reply".into(),
            schema: Json("{}".into()),
            tries: 2,
        },
        urgency: Urgency::Idle,
        limits: limits(),
    }
}

#[test]
fn private_none_effort_disables_messages_thinking_even_with_a_conflicting_setting() {
    let mut request = private_request(&private_run("none"), 256);
    for thinking in [None, Some(Json(r#"{"type":"adaptive"}"#.into()))] {
        request.thinking = thinking;
        let sent = wire(&request, Format::Messages, "lane").unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&sent.bytes).unwrap(),
            json!({
                "model":"m", "stream":true, "max_tokens":256, "metadata":{"user_id":"lane"},
                "cache_control":{"type":"ephemeral"}, "thinking":{"type":"disabled"},
                "output_config":{"format":{"type":"json_schema","schema":{}}},
                "tools":[],
                "system":[{"type":"text","text":"task","cache_control":{"type":"ephemeral"}}],
                "messages":[{"role":"user","content":[{"type":"text","text":"first"}]}]
            })
        );
    }
}

#[test]
fn private_none_effort_does_not_request_encrypted_reasoning_in_responses() {
    let request = private_request(&private_run("none"), 256);
    let sent = wire(&request, Format::Responses, "lane").unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&sent.bytes).unwrap(),
        json!({
            "model":"m", "stream":true, "store":false, "max_output_tokens":256,
            "prompt_cache_key":psys_outlets::wire::cache_key(&request),
            "reasoning":{"effort":"none"},
            "text":{"format":{"type":"json_schema","name":"reply","strict":true,"schema":{}}},
            "tools":[], "instructions":"task",
            "input":[{"role":"user","content":[{"type":"input_text","text":"first"}]}]
        })
    );
}

#[test]
fn responses_preserves_optional_fields_inside_array_items() {
    let mut run = private_run("none");
    let mut schema = json!({"type":"object","required":["claims"],"properties":{
        "claims":{"type":"array","items":{"type":"object","required":["line"],
            "properties":{"line":{"type":"integer"},"always":{"type":"boolean"}}}}
    }});
    for strict in [false, true] {
        run.shape.schema = Json(schema.to_string());
        let sent = wire(&private_request(&run, 256), Format::Responses, "lane").unwrap();
        let body: Value = serde_json::from_slice(&sent.bytes).unwrap();
        assert_eq!(body["text"]["format"]["strict"], strict);
        assert_eq!(body["text"]["format"]["schema"], schema);
        schema["properties"]["claims"]["items"]["required"] = json!(["line", "always"]);
    }
}

#[test]
fn private_input_is_separate_from_both_lane_keys() {
    let mut run = private_run("high");
    let first = private_request(&run, 256);
    run.input = "second".into();
    let second = private_request(&run, 256);
    assert_eq!(first.affinity, Affinity::Lane(run.lane.clone()));
    assert_eq!(first.lane, run.lane);
    assert_eq!(first.tools, vec![]);
    assert_eq!(first.shape, Some(run.shape.clone()));
    assert_eq!(first.instructions.fixed, "task");
    assert_eq!(second.messages[0].blocks, [text("second")]);
    assert_eq!(affinity(&first, b"salt"), affinity(&second, b"salt"));
    assert_eq!(
        psys_outlets::wire::cache_key(&first),
        psys_outlets::wire::cache_key(&second)
    );
    run.looks.push(Look {
        name: "ledger".into(),
        about: "read ledger".into(),
        schema: Json("{}".into()),
    });
    assert_eq!(
        private_request(&run, 256).tools,
        [Tool {
            name: "ledger".into(),
            about: "read ledger".into(),
            schema: Json("{}".into()),
        }]
    );
}

#[test]
fn replacing_a_withdrawn_summary_reports_the_cause_once() {
    let mut items = journal();
    words(&mut items, "original");
    push(&mut items, Entry::Shortened(shorten(3)));
    push(&mut items, used());
    push(&mut items, withdraw("memory"));
    let mut replacement = shorten(3);
    replacement.from.clear();
    replacement.summary = "safe replacement".into();
    push(&mut items, Entry::Shortened(replacement.clone()));
    let (request, reset) = projected(&items);
    assert_eq!(reset, Some(Reset::Withdrawn));
    assert_eq!(request.messages[0].blocks[0], text("safe replacement"));
    push(&mut items, used());
    assert_eq!(projected(&items), (request, None));
    push(&mut items, withdraw("unrelated"));
    push(&mut items, Entry::Shortened(replacement));
    assert_eq!(projected(&items).1, Some(Reset::Shortened));
}

#[test]
fn unseen_outcomes_follow_the_answer_and_its_result_group() {
    let mut items = journal();
    words(&mut items, "start");
    push(
        &mut items,
        answer(vec![call("child"), call("permission")], Some(Stop::Calls)),
    );
    for id in ["child", "permission"] {
        push(&mut items, Entry::Pending { id: id.into() });
    }
    words(&mut items, "another question");
    let sent = projected(&items).0;
    push(&mut items, Entry::Loop(events::Event::Ready { attempt: 2 }));
    push(
        &mut items,
        Entry::ChildSettled(ChildSettled {
            call_id: "child".into(),
            how: ChildHow::Done,
            result: "finished".into(),
        }),
    );
    push(
        &mut items,
        Entry::LateTool {
            id: "permission".into(),
            how: How::Blocked,
            text: "refused".into(),
            view: 0..7,
            from: vec![],
            gaps: Vec::new(),
            repeats: Vec::new(),
            files: Vec::new(),
        },
    );
    push(&mut items, used());
    for stop in [Stop::Done, Stop::Calls] {
        let mut completed = items.clone();
        let mut blocks = vec![text("answer")];
        if stop == Stop::Calls {
            blocks.push(call("next"));
        }
        push(&mut completed, answer(blocks.clone(), Some(stop.clone())));
        if stop == Stop::Calls {
            push(&mut completed, result("next"));
        }
        let next = projected(&completed).0;
        let tail = &next.messages[sent.messages.len()..];
        assert_eq!(tail[0].role, Role::Assistant);
        assert_eq!(tail[0].blocks, blocks);
        let late = &tail[1 + usize::from(stop == Stop::Calls)..];
        assert_eq!(late.len(), 2);
        assert_eq!(late[0].blocks, [text("read (child) Done\nfinished")]);
        assert_eq!(late[1].blocks, [text("read (permission) Blocked\nrefused")]);
        for format in [Format::Messages, Format::Responses] {
            let encode = |r: &Request| wire(r, format, &affinity(r, b"salt")).unwrap();
            assert!(encode(&sent).is_continued_by(&encode(&next)));
        }
    }
    for event in [
        events::Event::PowerOn,
        events::Event::Failed {
            attempt: 2,
            error: events::ModelError::Later,
        },
    ] {
        let mut retry = items.clone();
        push(&mut retry, Entry::Loop(event));
        let retried = projected(&retry).0;
        assert_eq!(retried.messages.len(), sent.messages.len() + 2);
        push(&mut retry, Entry::Loop(events::Event::Ready { attempt: 3 }));
        push(&mut retry, answer(vec![text("retry")], Some(Stop::Done)));
        assert_eq!(
            &projected(&retry).0.messages[..retried.messages.len()],
            retried.messages
        );
    }
}

#[test]
fn a_child_result_names_its_session_only_where_a_later_call_can_continue_it() {
    let started = |id: &str| {
        Entry::ChildStarted(ChildStarted {
            call_id: id.into(),
            child: key(&format!("child-{id}")),
            grant: ChildGrant {
                tools: vec![],
                folder: ".".into(),
                limits: limits(),
            },
            carry: None,
            route: None,
            brief: None,
        })
    };
    let settled = |id: &str, how, result: &str| {
        Entry::ChildSettled(ChildSettled {
            call_id: id.into(),
            how,
            result: result.into(),
        })
    };
    let resumable = r#"{"type":"object","properties":{"resume":{"type":"string"}}}"#;
    for (schema, named) in [(resumable, true), ("{}", false)] {
        let mut items = journal();
        let Entry::Opened(open) = &mut items[0].event else {
            unreachable!()
        };
        open.tools[0].schema = Json(schema.into());
        words(&mut items, "go");
        let ids = ["now", "empty", "lost", "late"];
        push(&mut items, answer(ids.map(call).into(), Some(Stop::Calls)));
        for id in ids {
            push(&mut items, started(id));
        }
        push(&mut items, settled("now", ChildHow::Done, "found"));
        push(&mut items, settled("empty", ChildHow::Failed, ""));
        // Nobody knows whether this one has stopped, so nothing may continue it.
        push(&mut items, settled("lost", ChildHow::Unknown, "no word"));
        push(&mut items, Entry::Pending { id: "late".into() });
        words(&mut items, "meanwhile");
        push(&mut items, answer(vec![text("ok")], Some(Stop::Done)));
        push(&mut items, settled("late", ChildHow::Done, "slow"));
        words(&mut items, "and");
        let request = projected(&items).0;
        let blocks = || request.messages.iter().flat_map(|m| &m.blocks);
        let results: Vec<_> = blocks()
            .filter_map(|block| match block {
                Block::Result { text, .. } => Some(
                    text.replace("<<<TOOL_OUTPUT_DATA_ONLY>>>\n", "")
                        .replace("\n<<<END_TOOL_OUTPUT_DATA_ONLY>>>", ""),
                ),
                _ => None,
            })
            .collect();
        let hint = |id: &str, gap: &str| {
            if named {
                format!("{gap}[child session: child-{id}]")
            } else {
                String::new()
            }
        };
        assert_eq!(results[0], format!("found{}", hint("now", "\n\n")));
        assert_eq!(results[1], hint("empty", ""));
        assert_eq!(results[2], "no word");
        let late = text(&format!("read (late) Done\nslow{}", hint("late", "\n\n")));
        assert!(blocks().any(|block| *block == late), "{request:?}");
        // Whoever reads the journal line by line gets the same words.
        let by_line = psys_outlets::replay::results(&items);
        let mut lines: Vec<_> = by_line.into_iter().collect();
        lines.sort_unstable();
        let lines: Vec<_> = lines.into_iter().map(|(_, text)| text).collect();
        assert_eq!(lines[..3], results[..3]);
        assert_eq!(lines[3], format!("slow{}", hint("late", "\n\n")));
    }
}

#[test]
fn deferred_child_can_finish_during_a_new_tool_batch() {
    let mut items = journal();
    words(&mut items, "go");
    push(&mut items, answer(vec![call("child")], Some(Stop::Calls)));
    push(&mut items, Entry::Pending { id: "child".into() });
    let first = projected(&items).0;
    push(&mut items, used());
    push(&mut items, answer(vec![call("new")], Some(Stop::Calls)));
    push(
        &mut items,
        Entry::ChildSettled(ChildSettled {
            call_id: "child".into(),
            how: ChildHow::Done,
            result: "finished".into(),
        }),
    );
    assert!(matches!(
        replay(&key("parent"), &items),
        Err(ModelError::Later { .. })
    ));
    push(&mut items, result("new"));
    let next = projected(&items).0;
    assert_eq!(&next.messages[..3], first.messages);
    assert!(matches!(&next.messages[4].blocks[..],[Block::Result{id,..}] if id=="new"));
    assert_eq!(
        next.messages[5].blocks,
        [text("read (child) Done\nfinished")]
    );
}

fn thought(name: &str) -> Block {
    Block::Opaque {
        model: "old".into(),
        provider: Format::Messages.name().into(),
        raw: Json(json!({"type":"thinking","thinking":name,"signature":"s"}).to_string()),
    }
}

/// The names of the thinking blocks and the texts that a request still has.
fn kept(items: &[Item]) -> (Vec<String>, Vec<String>) {
    let (request, _) = projected(items);
    let (mut thoughts, mut texts) = (vec![], vec![]);
    for block in request.messages.into_iter().flat_map(|m| m.blocks) {
        match block {
            Block::Opaque { raw, .. } => {
                let raw: Value = serde_json::from_str(&raw.0).unwrap();
                thoughts.push(raw["thinking"].as_str().unwrap_or("data").to_owned());
            }
            Block::Text(text) => texts.push(text),
            _ => {}
        }
    }
    (thoughts, texts)
}

fn turn(items: &mut Vec<Item>, name: &str) {
    words(items, &format!("ask {name}"));
    push(
        items,
        answer(vec![thought(name), text(name)], Some(Stop::Done)),
    );
    push(items, used());
}

#[test]
fn withdrawn_text_takes_only_the_signatures_that_covered_it() {
    let mut items = journal();
    turn(&mut items, "one");
    push(&mut items, Entry::Note("fixture".into(), note("memory")));
    turn(&mut items, "two");
    turn(&mut items, "three");
    assert_eq!(kept(&items).0, ["one", "two", "three"]);
    // Nothing on the wire refers to this source.
    push(&mut items, withdraw("unrelated"));
    assert_eq!(kept(&items).0, ["one", "two", "three"]);
    push(&mut items, withdraw("memory"));
    let (thoughts, texts) = kept(&items);
    assert_eq!(thoughts, ["one"]);
    for said in ["one", "two", "three"] {
        assert!(texts.contains(&said.to_owned()), "{said}");
    }
    assert!(!texts.contains(&"memory".to_owned()));
    // Later thinking was signed over the shorter history and stays valid,
    // also when the journal is read again.
    turn(&mut items, "four");
    assert_eq!(kept(&items).0, ["one", "four"]);
    push(&mut items, withdraw("memory"));
    assert_eq!(kept(&items).0, ["one", "four"]);
}

/// The source of a message in the session `name`.
fn line(name: &str, seq: u64) -> SourceRef {
    let session = json!({"product":"desk","person":"reader","agent":"agent","name":name});
    SourceRef {
        id: format!("line/{session}/{seq}/0"),
        revision: 1,
    }
}

#[test]
fn a_withdrawn_message_ends_the_signatures_that_covered_it() {
    let mut items = journal();
    turn(&mut items, "one");
    let asked = items.len() as u64 + 1;
    turn(&mut items, "two");
    turn(&mut items, "three");
    // A line of that number in a session that a note cites is another line.
    let mut cited = items.clone();
    let mut other = note("elsewhere");
    other.from = vec![line("elsewhere", asked)];
    push(&mut cited, Entry::Note("fixture".into(), other));
    let source = line("elsewhere", asked);
    push(&mut cited, Entry::Withdrawn { source });
    assert_eq!(kept(&cited).0, ["one", "two", "three"]);
    // In a fork of a fork it can be this line, which the caller has replaced.
    let Entry::Words(own) = &mut cited[asked as usize - 1].event else {
        panic!()
    };
    own.text = psys_types::output::WITHDRAWN.into();
    assert_eq!(kept(&cited).0, ["one"]);

    let source = line("fork", asked);
    push(&mut items, Entry::Withdrawn { source });
    assert_eq!(kept(&items).0, ["one"]);
    turn(&mut items, "four");
    assert_eq!(kept(&items).0, ["one", "four"]);
}

#[test]
fn a_result_that_repeats_a_withdrawn_line_is_never_sent_again() {
    let mut items = journal();
    turn(&mut items, "one");
    words(&mut items, "look it up");
    push(&mut items, answer(vec![call("a")], Some(Stop::Calls)));
    let mut quoting = result("a");
    let Entry::ToolResult { from, text, .. } = &mut quoting else {
        unreachable!()
    };
    from.push(source("memory"));
    *text = "secret".into();
    push(&mut items, quoting);
    push(
        &mut items,
        answer(vec![thought("two"), self::text("found")], Some(Stop::Done)),
    );
    assert!(format!("{:?}", projected(&items).0).contains("secret"));
    push(&mut items, withdraw("memory"));
    let sent = format!("{:?}", projected(&items).0);
    assert!(!sent.contains("secret") && sent.contains(psys_types::output::WITHDRAWN));
    assert_eq!(kept(&items).0, ["one"]);
}

#[test]
fn a_new_summary_or_the_loss_of_one_ends_every_earlier_signature() {
    let mut items = journal();
    push(&mut items, Entry::Note("fixture".into(), note("memory")));
    turn(&mut items, "one");
    turn(&mut items, "two");
    push(&mut items, Entry::Shortened(shorten(6)));
    assert_eq!(kept(&items).0, Vec::<String>::new());
    turn(&mut items, "three");
    assert_eq!(kept(&items).0, ["three"]);
    push(&mut items, withdraw("memory"));
    assert_eq!(kept(&items).0, Vec::<String>::new());
    turn(&mut items, "four");
    assert_eq!(kept(&items).0, ["four"]);
}

#[test]
fn a_withdrawal_keeps_the_calls_of_an_answer_and_the_state_of_other_formats() {
    let mut items = journal();
    push(&mut items, Entry::Note("fixture".into(), note("memory")));
    words(&mut items, "ask");
    let reasoning = Block::Opaque {
        model: "old".into(),
        provider: Format::Responses.name().into(),
        raw: Json(r#"{"type":"reasoning","encrypted_content":"e"}"#.into()),
    };
    let hidden = Block::Opaque {
        model: "old".into(),
        provider: Format::Messages.name().into(),
        raw: Json(r#"{"type":"redacted_thinking","data":"d"}"#.into()),
    };
    let blocks = vec![thought("a"), hidden, reasoning.clone(), call("c")];
    push(&mut items, answer(blocks, Some(Stop::Calls)));
    push(&mut items, result("c"));
    push(&mut items, withdraw("memory"));
    let (request, _) = projected(&items);
    let assistant = request
        .messages
        .iter()
        .find(|message| message.role == Role::Assistant)
        .unwrap();
    assert_eq!(assistant.blocks, [reasoning, call("c")]);
    // An answer of thinking alone leaves no empty message behind.
    let mut items = journal();
    push(&mut items, Entry::Note("fixture".into(), note("memory")));
    words(&mut items, "ask");
    push(&mut items, answer(vec![thought("a")], Some(Stop::Done)));
    push(&mut items, withdraw("memory"));
    let (request, _) = projected(&items);
    assert!(request.messages.iter().all(|m| !m.blocks.is_empty()));
}

#[test]
fn a_model_with_a_budget_gets_its_thinking_back() {
    let mut items = journal();
    let Entry::Opened(opening) = &mut items[0].event else {
        unreachable!()
    };
    opening.thinking = Some(Json(r#"{"type":"enabled","budget_tokens":2048}"#.into()));
    push(&mut items, Entry::Note("fixture".into(), note("memory")));
    turn(&mut items, "one");
    push(&mut items, withdraw("memory"));
    assert_eq!(kept(&items).0, ["one"]);
}

#[test]
fn a_large_result_recorded_in_part_names_what_was_left_out() {
    let text = "0123456789".repeat(psys_types::output::VIEW / 10 + 1);
    let left = |shown| text.len() - shown;
    let mut items = journal();
    words(&mut items, "go");
    push(
        &mut items,
        answer(vec![call("a"), call("b")], Some(Stop::Calls)),
    );
    push(&mut items, Entry::Pending { id: "a".into() });
    push(
        &mut items,
        Entry::ToolResult {
            id: "b".into(),
            text: text.clone(),
            how: How::Done,
            view: 0..4,
            from: vec![],
            gaps: Vec::new(),
            repeats: Vec::new(),
            files: Vec::new(),
        },
    );
    let late = items.len() as u64 + 1;
    push(
        &mut items,
        Entry::LateTool {
            id: "a".into(),
            text: text.clone(),
            how: How::Done,
            view: 6..10,
            from: vec![],
            gaps: Vec::new(),
            repeats: Vec::new(),
            files: Vec::new(),
        },
    );
    let seen = |items: &[Item]| format!("{:?}", projected(items).0.messages);
    let request = seen(&items);
    assert!(request.contains(&format!("0123\\n[{} more bytes", left(4))));
    assert!(request.contains("[6 earlier bytes of output omitted.]\\n6789"));
    // A handoff narrows the same result and still counts from its start.
    let mut summary = shorten(late - 1);
    summary.views = vec![(late, 6..8)];
    summary.anchors.open_calls.push("a".into());
    let narrowed = psys_outlets::replay::narrowed(&items, &summary);
    push(&mut items, Entry::Shortened(summary));
    let request = seen(&items);
    assert!(
        request.contains("[6 earlier bytes of output omitted.]\\n67\\n[")
            && !request.contains("6789")
    );
    assert!(request.contains(&format!("[{} more bytes", left(8))));
    let [Some(narrowed)] = &narrowed[..] else {
        panic!("no result");
    };
    let quoted = format!("{narrowed:?}");
    assert!(request.contains(quoted.trim_matches('"')), "{narrowed}");
}

#[test]
#[expect(clippy::single_range_in_vec_init, reason = "a list of one gap")]
fn gaps_replay_in_direct_and_late_results_and_leave_the_others_unchanged() {
    let mut items = journal();
    words(&mut items, "go");
    push(
        &mut items,
        answer(vec![call("a"), call("b"), call("c")], Some(Stop::Calls)),
    );
    let folded = |entry| match entry {
        Entry::ToolResult {
            id,
            how,
            view,
            from,
            ..
        } => (id, how, view, from),
        _ => unreachable!(),
    };
    push(&mut items, Entry::Pending { id: "a".into() });
    let (id, how, _, from) = folded(result("b"));
    push(
        &mut items,
        Entry::ToolResult {
            id,
            text: "0123456789".into(),
            how,
            view: 0..10,
            from: from.clone(),
            gaps: vec![2..4, 6..9],
            repeats: vec![],
            files: vec![],
        },
    );
    push(&mut items, result("c"));
    push(
        &mut items,
        Entry::LateTool {
            id: "a".into(),
            text: "abcdef".into(),
            how,
            view: 0..6,
            from,
            gaps: vec![1..5],
            repeats: vec![],
            files: vec![],
        },
    );
    let seen = format!("{:?}", projected(&items).0.messages);
    assert!(seen.contains("01\\n[2 bytes of output omitted here.]\\n45\\n[3 bytes"));
    assert!(seen.contains("a\\n[4 bytes of output omitted here.]\\nf"));
    assert!(seen.contains(r#"text: "output""#));
    assert_eq!(seen, format!("{:?}", projected(&items).0.messages));
}

#[test]
fn files_come_before_their_words_and_a_summary_keeps_only_their_names() {
    let file = |name: &str, mime: &str| FileRef {
        sha256: "0".repeat(64),
        size: 9,
        mime: mime.into(),
        name: name.into(),
    };
    let say = |id, text: &str, files| {
        Entry::Words(Message {
            id: MessageId(id),
            text: text.into(),
            delivery: Delivery::Immediate,
            files,
            speaker: None,
        })
    };
    let mut items = journal();
    let events = vec![
        say(2, "Read it.", vec![file("plan.pdf", "application/pdf")]),
        Entry::Placed(MessageId(2)),
        Entry::Ended {
            why: "done".into(),
            answer: None,
        },
        say(5, "And this.", vec![file("a.png", "image/png")]),
        Entry::Placed(MessageId(5)),
    ];
    for event in events {
        push(&mut items, event);
    }
    let blocks = |items: &[Item]| -> Vec<Block> {
        let (_, request, _) = replay(&key("parent"), items).unwrap();
        request
            .messages
            .into_iter()
            .flat_map(|m| m.blocks)
            .collect()
    };
    let all = blocks(&items);
    assert!(matches!(&all[0], Block::Media { file, data: None } if file.name == "plan.pdf"));
    assert_eq!(all[1], Block::Text("Read it.".into()));
    push(
        &mut items,
        Entry::Shortened(Shortened {
            cut: 4,
            views: vec![],
            summary: "A plan was read.".into(),
            from: vec![],
            notes: vec![],
            anchors: Anchors::default(),
            reason: "budget".into(),
            marked: false,
        }),
    );
    let short = blocks(&items);
    assert!(
        matches!(&short[1], Block::Text(text) if text.ends_with("\n- plan.pdf · PDF · entry 2"))
    );
    assert!(matches!(&short[2], Block::Media { file, .. } if file.name == "a.png"));
    assert_eq!(short.len(), 4);
}
