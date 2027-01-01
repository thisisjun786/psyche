// SPDX-License-Identifier: AGPL-3.0-only
//! What a cut keeps of tool output, and what its handoff promises.
use crate::compact::{Budget, Error, PREPARED, Recovery, Trigger, plan, recover, views};
use psys_types::{output::LOOK_BACK, *};

fn opened(look_back: bool) -> Entry {
    let name = if look_back { LOOK_BACK } else { "read" };
    Entry::Opened(Box::new(Opening {
        affinity: SessionKey {
            owner: Owner::new("p", "u", "a").unwrap(),
            name: "work".into(),
        },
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
    }))
}

fn push(items: &mut Vec<Item>, event: Entry) -> u64 {
    let seq = items.len() as u64 + 1;
    items.push(Item {
        seq,
        revision: 1,
        at: At(0),
        run: RunId(1),
        event,
    });
    seq
}

fn say(items: &mut Vec<Item>, id: u64) {
    let id = MessageId(id);
    push(
        items,
        Entry::Words(Message {
            id,
            delivery: Delivery::Immediate,
            text: "go".into(),
            files: vec![],
            speaker: None,
        }),
    );
    push(items, Entry::Placed(id));
}

/// Every call of one batch with its tool, outcome and text. The seqs of the results.
fn batch(items: &mut Vec<Item>, calls: &[(&str, &str, How, String)]) -> Vec<u64> {
    let blocks = calls.iter().map(|(id, tool, ..)| Block::Call {
        id: (*id).into(),
        item_id: None,
        tool: (*tool).into(),
        args: Json("{}".into()),
    });
    let answer = Answer {
        blocks: blocks.collect(),
        end: Some(Stop::Calls),
        native_stop: None,
    };
    push(
        items,
        Entry::Answer {
            request: 1,
            attempt: 1,
            answer,
        },
    );
    let results = calls.iter().map(|(id, tool, how, text)| {
        let result = Entry::ToolResult {
            id: (*id).into(),
            view: output::view(Some(tool), *how, text),
            text: text.clone(),
            how: *how,
            from: vec![],
            gaps: Vec::new(),
            repeats: Vec::new(),
            files: Vec::new(),
        };
        push(items, result)
    });
    results.collect()
}

fn local(recovery: Recovery) -> Shortened {
    recovery.finish(Err(ModelError::TooLong), vec![]).unwrap()
}

/// What the views of a cut leave of the result `seq`.
fn kept<'a>(items: &'a [Item], cut: &Shortened, seq: u64) -> &'a str {
    let Entry::ToolResult { text, view, .. } = &items[seq as usize - 1].event else {
        panic!()
    };
    let narrowed = cut.views.iter().find(|(at, _)| *at == seq);
    &text[narrowed.map_or(view.clone(), |(_, range)| range.clone())]
}

#[test]
fn shell_stopped_and_unknown_outputs_keep_the_end_that_names_the_error() {
    let long = |last: &str| format!("first 줄\n{}{last}", "중간 🍊 줄\n".repeat(9_000));
    let mut items = vec![];
    push(&mut items, opened(false));
    say(&mut items, 1);
    let calls = [
        ("a", "shell", How::Failed, long("error: 끝 a")),
        ("b", "read", How::Cut, long("error: 끝 b")),
        ("c", "read", How::Unknown, long("error: 끝 c")),
        ("d", "read", How::Done, long("last d")),
        ("e", "read", How::Failed, long("last e")),
    ];
    let seqs = batch(&mut items, &calls);
    let cut = local(recover(&items, None, |_| 0).unwrap());
    for (seq, (id, ..)) in seqs.iter().zip(&calls) {
        let kept = kept(&items, &cut, *seq);
        let ends = kept.ends_with(&format!("error: 끝 {id}"));
        assert_eq!(ends, ["a", "b", "c"].contains(id), "{id}");
        assert_eq!(kept.starts_with("first 줄"), !ends, "{id}");
        assert!((1_000..=4_096).contains(&kept.len()), "{id} {}", kept.len());
    }
    // A second cut leaves what fits where it is, so no range drifts.
    push(&mut items, Entry::Shortened(cut.clone()));
    say(&mut items, 2);
    let again = local(recover(&items, None, |_| 0).unwrap());
    assert_eq!(again.views, cut.views);
    let Entry::Shortened(prior) = &items.iter().rev().nth(2).unwrap().event else {
        panic!()
    };
    assert!(views(&items, prior.cut, &prior.anchors, false).unwrap() == prior.views);
}

#[test]
fn a_recorded_head_stays_until_a_new_cut_has_to_shorten_it() {
    let text = format!("first{}error: last", "-".repeat(20_000));
    let mut items = vec![];
    push(&mut items, opened(false));
    say(&mut items, 1);
    let results = batch(&mut items, &[("a", "shell", How::Failed, text)]);
    let mut cut = local(recover(&items, None, |_| 0).unwrap());
    // An earlier version kept the start.
    cut.views = vec![(results[0], 0..4_000)];
    push(&mut items, Entry::Shortened(cut.clone()));
    say(&mut items, 2);
    let same = local(recover(&items, None, |_| 0).unwrap());
    assert_eq!(same.views, cut.views);
    // Enough others that the old range no longer fits.
    let many: Vec<_> = (0..16)
        .map(|n| (["x", "y"][n % 2], "shell", How::Done, "z".repeat(9_000)))
        .collect();
    for pair in many.chunks(2) {
        batch(&mut items, pair);
        say(&mut items, 3);
    }
    let next = local(recover(&items, None, |_| 0).unwrap());
    assert!(kept(&items, &next, results[0]).ends_with("error: last"));
}

#[test]
fn short_outputs_leave_their_room_to_the_long_ones() {
    let mut items = vec![];
    push(&mut items, opened(false));
    say(&mut items, 1);
    let ids: Vec<_> = (0..40).map(|n| format!("call-{n}")).collect();
    let calls: Vec<_> = ids
        .iter()
        .enumerate()
        .map(|(n, id)| {
            let size = if n < 38 { 60 } else { 30_000 };
            (id.as_str(), "read", How::Done, "o".repeat(size))
        })
        .collect();
    let seqs = batch(&mut items, &calls);
    let cut = local(recover(&items, None, |_| 0).unwrap());
    let sizes: Vec<_> = seqs
        .iter()
        .map(|seq| kept(&items, &cut, *seq).len())
        .collect();
    // An equal share would have left 409 bytes of each long one.
    assert!(sizes[..38].iter().all(|size| *size == 60), "{sizes:?}");
    assert_eq!(sizes[38..], [4_096, 4_096]);
    assert_eq!(cut.views.len(), 2);

    // An output that the notice would only make longer stays whole.
    let mut items = vec![];
    push(&mut items, opened(false));
    say(&mut items, 1);
    batch(&mut items, &[("a", "read", How::Done, "o".repeat(4_200))]);
    let cut = local(recover(&items, None, |_| 0).unwrap());
    assert_eq!(cut.views, []);
    assert!(!cut.summary.contains("shortened"), "{}", cut.summary);
}

#[test]
fn each_handoff_states_what_is_open_now_and_repeats_no_notice() {
    const TOOL: &str = "Use look_back to find and read their exact text.";
    for look_back in [false, true] {
        let mut items = vec![];
        push(&mut items, opened(look_back));
        say(&mut items, 1);
        let long = "o".repeat(90_000);
        batch(&mut items, &[("a", "read", How::Done, long.clone())]);
        say(&mut items, 2);
        let blocks = vec![Block::Call {
            id: "child".into(),
            item_id: None,
            tool: "delegate".into(),
            args: Json("{}".into()),
        }];
        let answer = Answer {
            blocks,
            end: Some(Stop::Calls),
            native_stop: None,
        };
        push(
            &mut items,
            Entry::Answer {
                request: 2,
                attempt: 1,
                answer,
            },
        );
        push(&mut items, Entry::Pending { id: "child".into() });
        let mut first = local(recover(&items, None, |_| 0).unwrap());
        // The first cut covers the open call, as a summary by the model does.
        first.cut = items.last().unwrap().seq;
        first.anchors.open_calls = vec!["child".into()];
        first.summary = first.summary.replace(
            "Context limit reached.",
            "Awaiting a later result for call \"child\"\nThe goal is amber.\nContext limit reached.",
        );
        push(&mut items, Entry::Shortened(first));
        push(
            &mut items,
            Entry::LateTool {
                id: "child".into(),
                text: "done".into(),
                view: 0..4,
                how: How::Done,
                from: vec![],
                gaps: Vec::new(),
                repeats: Vec::new(),
                files: Vec::new(),
            },
        );
        say(&mut items, 3);
        batch(&mut items, &[("b", "read", How::Done, long.clone())]);
        assert!(!matches!(
            recover(&items, None, |_| 0),
            Err(Error::StillTooLong)
        ));
        let mut next = local(recover(&items, None, |_| 0).unwrap());
        for turn in 4..7 {
            assert!(next.summary.contains("The goal is amber."));
            let count = |text: &str| next.summary.matches(text).count();
            assert_eq!(count("Context limit reached."), 1, "{}", next.summary);
            assert_eq!(count(TOOL), usize::from(look_back), "{}", next.summary);
            assert_eq!(count(LOOK_BACK), usize::from(look_back));
            assert_eq!(count("may be shortened."), usize::from(!look_back));
            assert_eq!(
                count("Awaiting a later result"),
                next.anchors.open_calls.len(),
                "{}",
                next.summary
            );
            push(&mut items, Entry::Shortened(next));
            say(&mut items, turn);
            next = local(recover(&items, None, |_| 0).unwrap());
        }
    }
}

#[test]
fn many_outputs_a_little_over_their_share_stay_within_the_room() {
    let mut items = vec![];
    push(&mut items, opened(false));
    say(&mut items, 1);
    let ids: Vec<_> = (0..40).map(|n| format!("call-{n}")).collect();
    let calls: Vec<_> = ids
        .iter()
        .map(|id| (id.as_str(), "read", How::Done, "o".repeat(650)))
        .collect();
    let seqs = batch(&mut items, &calls);
    let cut = local(recover(&items, None, |_| 0).unwrap());
    let size: usize = seqs.iter().map(|seq| kept(&items, &cut, *seq).len()).sum();
    assert!((12 * 1024..=16 * 1024).contains(&size), "{size}");
}

#[test]
fn a_result_that_came_after_the_accepted_request_is_not_called_open() {
    let mut items = vec![];
    push(&mut items, opened(false));
    say(&mut items, 1);
    let call = |id: &str| Block::Call {
        id: id.into(),
        item_id: None,
        tool: "delegate".into(),
        args: Json("{}".into()),
    };
    let answer = Entry::Answer {
        request: 1,
        attempt: 1,
        answer: Answer {
            blocks: vec![call("back"), call("away")],
            end: Some(Stop::Calls),
            native_stop: None,
        },
    };
    push(&mut items, answer);
    push(&mut items, Entry::Pending { id: "back".into() });
    let through = push(&mut items, Entry::Pending { id: "away".into() });
    let late = Entry::LateTool {
        id: "back".into(),
        text: "done".into(),
        view: 0..4,
        how: How::Done,
        from: vec![],
        gaps: Vec::new(),
        repeats: Vec::new(),
        files: Vec::new(),
    };
    push(&mut items, late);
    say(&mut items, 2);
    let (_, request, _) = psys_outlets::replay::replay(
        &SessionKey {
            owner: Owner::new("p", "u", "a").unwrap(),
            name: "work".into(),
        },
        &items[..through as usize],
    )
    .unwrap();
    for reply in [Ok("The goal.".to_owned()), Err(ModelError::TooLong)] {
        let accepted = crate::compact::Accepted {
            through,
            request: &request,
            room: 1_000,
        };
        let recovery = recover(&items, Some(accepted), |_| 0).unwrap();
        let cut = recovery.finish(reply, vec![]).unwrap();
        assert_eq!(cut.anchors.open_calls, ["back", "away"]);
        assert!(cut.summary.contains(r#"result for call "away""#));
        assert!(!cut.summary.contains("back"), "{}", cut.summary);
    }
}

#[test]
fn a_handoff_keeps_its_own_words_when_a_later_cut_carries_it() {
    const WORDS: &str = "The log says:\r\nTool results may be shortened.\nAwaiting a later result for call \"x\"\n\nKeep that line.\n";
    let mut items = vec![];
    push(&mut items, opened(false));
    say(&mut items, 1);
    batch(&mut items, &[("a", "read", How::Done, "o".repeat(90_000))]);
    let mut first = local(recover(&items, None, |_| 0).unwrap());
    first.summary.insert_str(0, WORDS);
    push(&mut items, Entry::Shortened(first));
    say(&mut items, 2);
    batch(&mut items, &[("b", "read", How::Done, "o".repeat(90_000))]);
    let next = local(recover(&items, None, |_| 0).unwrap());
    let added =
        "\nContext limit reached. Details are missing here.\nTool results may be shortened.";
    assert_eq!(next.summary, format!("{WORDS}{added}"));
}

/// The parts around a gap are what an earlier step chose to keep. A cut must
/// not drop them for bytes that no request carries.
#[test]
#[expect(clippy::single_range_in_vec_init, reason = "a list of one gap")]
fn a_cut_counts_only_what_the_gaps_of_a_result_leave() {
    let long = "0123456789".repeat(4_000);
    let mut items = vec![];
    push(&mut items, opened(false));
    say(&mut items, 1);
    let calls = [("wide", "read", How::Done, long.clone())];
    let seq = batch(&mut items, &calls)[0];
    say(&mut items, 2);
    let Entry::ToolResult { gaps, .. } = &mut items[seq as usize - 1].event else {
        panic!()
    };
    *gaps = vec![500..39_500];
    assert_eq!(views(&items, 1, &Anchors::default(), true).unwrap(), []);
    // A gap as long as what may stay does not push out what can be seen.
    let Entry::ToolResult { gaps, .. } = &mut items[seq as usize - 1].event else {
        panic!()
    };
    *gaps = vec![0..20_000];
    let narrowed = views(&items, 1, &Anchors::default(), true).unwrap();
    assert_eq!(narrowed, [(seq, 0..24_096)]);
    // Without the gap it is far too long.
    let Entry::ToolResult { gaps, .. } = &mut items[seq as usize - 1].event else {
        panic!()
    };
    gaps.clear();
    assert_eq!(
        views(&items, 1, &Anchors::default(), true).unwrap().len(),
        1
    );
}

#[test]
fn a_prepared_summary_says_only_what_is_still_open_when_it_is_used() {
    let mut items = vec![];
    push(&mut items, opened(false));
    say(&mut items, 1);
    let blocks = ["back", "away"].map(|id| Block::Call {
        id: id.into(),
        item_id: None,
        tool: "delegate".into(),
        args: Json("{}".into()),
    });
    let answer = Answer {
        blocks: blocks.into(),
        end: Some(Stop::Calls),
        native_stop: None,
    };
    let answer = Entry::Answer {
        request: 1,
        attempt: 1,
        answer,
    };
    push(&mut items, answer);
    push(&mut items, Entry::Pending { id: "back".into() });
    push(&mut items, Entry::Pending { id: "away".into() });
    say(&mut items, 2);
    say(&mut items, 3);
    let budget = Budget {
        window: 100,
        reserve: 10,
        recent: 1,
    };
    let policy = || (budget, Trigger::Automatic { used: u64::MAX });
    let used_then = plan(&items, policy(), |_| 10).unwrap().unwrap();
    let mut used_later = plan(&items, policy(), |_| 10).unwrap().unwrap();
    // While the summary is made, one of the two comes back.
    let late = Entry::LateTool {
        id: "back".into(),
        text: "done".into(),
        view: 0..4,
        how: How::Done,
        from: vec![],
        gaps: Vec::new(),
        repeats: Vec::new(),
        files: Vec::new(),
    };
    let settled = push(&mut items, late);
    say(&mut items, 4);
    used_later.renew(&items, false).unwrap();
    assert_eq!(used_later.through, items.last().unwrap().seq);
    let [then, later] =
        [used_then, used_later].map(|cut| cut.finish(Some("The goal.".into()), vec![]).unwrap());
    assert!(then.summary.contains(r#"result for call "back""#));
    assert!(!later.summary.contains("back"), "{}", later.summary);
    assert!(later.summary.contains(r#"result for call "away""#));
    // The cut has not moved, so the result follows it as it was recorded.
    assert_eq!((then.cut, &then.anchors), (later.cut, &later.anchors));
    assert!(later.cut < settled);
    assert_eq!(later.reason, PREPARED);
}
