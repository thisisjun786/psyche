// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psys_types::{Affinity, Instructions, Json, Lane};

fn request(max_output: u32, thinking: Option<u32>) -> Request {
    Request {
        model: "fixture".into(),
        thinking: thinking.map(|n| Json(format!(r#"{{"type":"enabled","budget_tokens":{n}}}"#))),
        effort: String::new(),
        max_output,
        lane: Lane("chat".into()),
        affinity: Affinity::Lane(Lane("chat".into())),
        tools: vec![],
        instructions: Instructions::default(),
        messages: vec![],
        shape: None,
    }
}

fn fitted(window: Option<u64>, used: u64, max_output: u32, thinking: Option<u32>) -> u32 {
    let mut request = request(max_output, thinking);
    fit_output(window, used, &mut request);
    request.max_output
}

#[test]
fn output_shrinks_in_halves_to_the_room_its_prompt_leaves() {
    for (window, used, expected) in [
        // Without a known window the provider decides.
        (None, u64::MAX, 32_768),
        (Some(0), 1, 32_768),
        (Some(200_000), 100_000, 32_768),
        // The limit may use all the room up to the margin, and no more.
        (Some(100_000), 63_136, 32_768),
        (Some(100_000), 63_137, 16_384),
        // A growing prompt keeps the same limit until the next halving.
        (Some(100_000), 79_520, 16_384),
        (Some(100_000), 79_521, 8_192),
        (Some(100_000), 91_808, 4_096),
        // Too little for an answer. A length refusal starts recovery instead.
        (Some(100_000), 91_809, 32_768),
        (Some(2_048), 100, 32_768),
        (Some(100_000), u64::MAX, 32_768),
    ] {
        let limit = fitted(window, used, 32_768, None);
        assert_eq!(limit, expected, "{window:?} {used}");
    }
    // A small limit is never raised.
    assert_eq!(fitted(Some(100_000), 0, 700, None), 700);
    assert_eq!(fitted(Some(100_000), 95_000, 700, None), 700);
}

#[test]
fn output_never_shrinks_into_the_thinking_budget() {
    let window = Some(100_000);
    assert_eq!(fitted(window, 75_000, 32_768, Some(10_000)), 16_384);
    assert_eq!(fitted(window, 80_000, 32_768, Some(10_000)), 14_096);
    assert_eq!(fitted(window, 85_000, 32_768, Some(10_000)), 32_768);
    // Disabled thinking needs no room.
    let mut off = request(32_768, Some(10_000));
    off.effort = "none".into();
    fit_output(window, 85_000, &mut off);
    assert_eq!(off.max_output, 8_192);
}

#[test]
fn files_leave_room_for_the_prompt_around_them_and_an_answer() {
    let key = crate::live::events::equiv_tests::key("chat");
    let opening = psys_types::Opening {
        max_output: 32_768,
        fixed: "a".repeat(40_000),
        ..crate::live::events::equiv_tests::opening(&key, "/", vec![])
    };
    let item = |seq, event| Item {
        seq,
        revision: seq,
        at: psys_types::At(0),
        run: psys_types::RunId(1),
        event,
    };
    let mut items = vec![item(1, Entry::Opened(Box::new(opening)))];
    let room = |items: &[Item], window| room_for_files(&key, items, window).unwrap();
    // 10,000 tokens of instructions, the margin and the least answer.
    assert_eq!(room(&items, 100_000), 100_000 - 10_000 - 4_096 - 4_096);
    assert_eq!(room(&items, 18_191), 0);
    // The current model decides how much it thinks.
    items.push(item(
        2,
        Entry::ModelChanged {
            model: "other".into(),
            format: psys_types::Format::Messages,
            effort: String::new(),
            thinking: request(0, Some(10_000)).thinking,
            reason: String::new(),
        },
    ));
    assert_eq!(room(&items, 100_000), 100_000 - 20_000 - 4_096 - 4_096);
}

#[test]
fn shortening_leaves_room_for_the_full_output_only_in_a_large_window() {
    for (window, max_output, reserve) in [
        (200_000, 8_192, 16_384),
        (200_000, 32_768, 36_864),
        (200_000, 64_000, 68_096),
        // A larger output limit cannot take most of a small window.
        (40_000, 32_768, 20_000),
        (18_384, 32_768, 16_384),
        (8_000, 32_768, 4_000),
    ] {
        assert_eq!(budget(window, &request(max_output, None)).reserve, reserve);
    }
}

/// A cut is planned from these estimates, so they count what replay sends.
#[test]
fn the_estimate_of_a_result_counts_the_text_that_a_request_carries() {
    use psys_types::{
        Answer, At, ChildGrant, How, Limits, Opening, Owner, RunId, SessionKey, Tool,
    };
    let key = SessionKey {
        owner: Owner::new("p", "u", "a").unwrap(),
        name: "work".into(),
    };
    let long = "0123456789".repeat(9_000);
    for (look_back, marked, view, narrowed) in [
        (false, false, 0..long.len(), Some(0..4_000)),
        (false, false, 40_000..long.len(), None),
        (false, true, 0..long.len(), Some(80_000..84_000)),
        (true, true, 0..long.len(), Some(80_000..84_000)),
        (true, false, 0..48_000, None),
    ] {
        let name = if look_back { "look_back" } else { "read" };
        let opening = Opening {
            affinity: key.clone(),
            format: Format::Messages,
            model: "m".into(),
            effort: String::new(),
            thinking: None,
            max_output: 1,
            lane: Lane("chat".into()),
            fixed: String::new(),
            tail: String::new(),
            tools: vec![Tool {
                name: name.into(),
                about: String::new(),
                schema: Json("{}".into()),
            }],
            shape: None,
            grant: ChildGrant {
                folder: ".".into(),
                tools: vec![name.into()],
                limits: Limits {
                    turns: 1,
                    retries: 1,
                    deaths: 1,
                    all_deaths: 1,
                    ms: 1,
                },
            },
            parent: None,
        };
        let mut events = vec![
            Entry::Opened(Box::new(opening)),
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
                text: long.clone(),
                how: How::Unknown,
                view,
                from: vec![],
                gaps: Vec::new(),
                repeats: Vec::new(),
                files: Vec::new(),
            },
        ];
        if let Some(range) = narrowed {
            events.push(Entry::Shortened(Shortened {
                cut: 1,
                summary: "s".into(),
                from: vec![],
                notes: vec![],
                anchors: Default::default(),
                reason: String::new(),
                views: vec![(3, range)],
                marked,
            }));
        }
        let items: Vec<_> = (1..)
            .zip(events)
            .map(|(seq, event)| Item {
                seq,
                revision: 1,
                at: At(0),
                run: RunId(1),
                event,
            })
            .collect();
        let (_, request, _) = replay(&key, &items).unwrap();
        let sent = request
            .messages
            .iter()
            .flat_map(|m| &m.blocks)
            .find_map(|block| match block {
                Block::Result { text, .. } => Some(text.len() as u64),
                _ => None,
            })
            .unwrap();
        assert_eq!(Costs::new(&items).item(&items[2]), sent.div_ceil(4) + 8);
    }
}

#[test]
fn a_local_excerpt_keeps_the_cause_that_a_failed_call_names_last() {
    let result = |text: String, error| ConversationItem {
        role: Role::User,
        blocks: vec![Block::Result {
            id: "call".into(),
            text,
            error,
        }],
    };
    let long = "한".repeat(900);
    let failed = extract(&[result(format!("first {long} last cause"), true)]);
    assert!(
        failed.ends_with("last cause") && !failed.contains("first"),
        "{failed}"
    );
    let done = extract(&[result(format!("first {long} last"), false)]);
    assert!(done.contains("first") && !done.contains("last"), "{done}");
}

#[test]
fn the_excerpt_budget_includes_speakers_and_line_breaks() {
    for text in ["x".repeat(300), "波".repeat(100)] {
        let message = ConversationItem {
            role: Role::User,
            blocks: vec![Block::Text(text)],
        };
        let excerpt = extract(&vec![message; 4]);
        assert_eq!(excerpt.lines().count(), 4);
        assert!(excerpt.len() <= 1024, "{}", excerpt.len());
    }
}
