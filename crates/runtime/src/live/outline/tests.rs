// SPDX-License-Identifier: AGPL-3.0-only
#![expect(clippy::single_range_in_vec_init, reason = "a list of one gap")]
use super::*;

struct Fixed(fn(Printed) -> Shown);
impl Outline for Fixed {
    fn outline(&self, printed: Printed, _: Cancel) -> BoxFuture<'_, Shown> {
        Box::pin(async move { (self.0)(printed) })
    }
}

struct Silent;
impl Outline for Silent {
    fn outline(&self, _: Printed, _: Cancel) -> BoxFuture<'_, Shown> {
        Box::pin(std::future::pending())
    }
}

async fn ask(outline: impl Outline + 'static, mut result: ActResult) -> (ActResult, usize) {
    let question = Question {
        outline: Arc::new(outline),
        tool: "shell".into(),
        args: "{}".into(),
        focus: Focus::default(),
        withdrawn: vec![],
        earlier: vec![],
    };
    let gaps = question.ask(&mut result).await.gaps;
    (result, gaps.iter().map(Range::len).sum())
}

#[tokio::test(start_paused = true)]
async fn an_outline_that_fails_changes_nothing() {
    let text = "한 줄\n".repeat(100);
    let done = || ActResult::Completed(text.clone());
    let cut = |printed: Printed| Shown::without(vec![4..printed.text.len() + 9]);
    // Rounded outward to whole characters and clipped to the text.
    assert_eq!(ask(Fixed(cut), done()).await, (done(), text.len() - 4));
    assert_eq!(
        ask(Fixed(|_| panic!("a broken outline")), done()).await,
        (done(), 0)
    );
    assert_eq!(ask(Silent, done()).await, (done(), 0));
    let short = ActResult::Completed("한 줄".into());
    for other in [
        short,
        ActResult::Failed(text.clone()),
        ActResult::Unknown,
        ActResult::Interrupted,
        ActResult::Quoted {
            files: vec![],
            text: text.clone(),
            from: vec![],
        },
        ActResult::Stopped {
            gone: true,
            text: text.clone(),
        },
    ] {
        let never = Fixed(|_| panic!("nobody asks about this"));
        assert_eq!(ask(never, other.clone()).await, (other, 0));
    }
    let (other, _) = ask(Fixed(|_| Shown::instead("sorted".into())), done()).await;
    assert_eq!(other, ActResult::Completed("sorted".into()));
}

#[test]
fn both_ends_show_only_if_everything_left_fits() {
    let view = psys_types::output::VIEW;
    let text = "a".repeat(view * 2);
    let entry = |result: ActResult, gap: Range<usize>| {
        let mut entry = result.into_entry("call".into());
        let parts = LeftOut {
            gaps: vec![gap],
            repeats: vec![],
        };
        leave_out(&mut entry, Some(&parts));
        match entry {
            Entry::ToolResult { view, gaps, .. } => (view, gaps),
            other => panic!("{other:?}"),
        }
    };
    let done = || ActResult::Completed(text.clone());
    let fits = 10..view + 10;
    assert_eq!(entry(done(), fits.clone()), (0..view * 2, vec![fits]));
    assert_eq!(entry(done(), 10..20), (0..usize::MAX, vec![10..20]));
    // Not for this text.
    assert_eq!(entry(done(), 10..view * 3), (0..usize::MAX, vec![]));
    let failed = ActResult::Failed(text.clone());
    assert_eq!(entry(failed, 10..20), (0..usize::MAX, vec![]));
}

fn items(events: Vec<Entry>) -> Vec<Item> {
    (1..)
        .zip(events)
        .map(|(seq, event)| Item {
            seq,
            revision: 1,
            at: psys_types::At(0),
            run: psys_types::RunId(1),
            event,
        })
        .collect()
}

fn asked(id: u64, text: &str) -> [Entry; 2] {
    let id = MessageId(id);
    let words = psys_types::Message {
        id,
        text: text.into(),
        delivery: psys_types::Delivery::Immediate,
        files: vec![],
        speaker: None,
    };
    [Entry::Words(words), Entry::Placed(id)]
}

fn replied(text: &str, calls: &[(&str, &str)]) -> Entry {
    let mut blocks = vec![Block::Text(text.into())];
    blocks.extend(calls.iter().map(|(tool, args)| Block::Call {
        item_id: None,
        id: format!("{tool} {args}"),
        tool: (*tool).into(),
        args: psys_types::Json((*args).into()),
    }));
    let end = if calls.is_empty() {
        Stop::Done
    } else {
        Stop::Calls
    };
    Entry::Answer {
        request: 1,
        attempt: 1,
        answer: psys_types::Answer {
            blocks,
            end: Some(end),
            native_stop: None,
        },
    }
}

fn got(call: &str, text: &str) -> Entry {
    ActResult::Completed(text.into()).into_entry(call.into())
}

#[test]
fn a_scorer_learns_the_first_goal_the_latest_request_and_the_end_of_the_last_words() {
    let plan = format!(
        "{}\nNext I look for the retry limit.",
        "I read much. ".repeat(400)
    );
    let mut events = Vec::from(asked(1, "Make uploads survive a lost connection."));
    events.push(replied("It starts in net.rs. Shall I change it?", &[]));
    events.extend(asked(2, "Yes, do it."));
    events.push(replied(
        &plan,
        &[("grep", r#"{"pattern":"retry"}"#), ("read", "{}")],
    ));
    let found = focus(&items(events.clone()));
    assert_eq!(
        found.task,
        "Make uploads survive a lost connection.\n\nThe latest request: Yes, do it."
    );
    assert!(found.said.ends_with("Next I look for the retry limit."));
    assert!(found.said.len() <= WORDS && found.intent == found.said);
    assert_eq!(found.commands, [r#"grep {"pattern":"retry"}"#, "read {}"]);

    // The first request alone is not said twice.
    assert_eq!(focus(&items(events[..3].to_vec())).task, {
        "Make uploads survive a lost connection."
    });
    // A withdrawn goal leaves nothing behind, and the next one counts.
    events[0] = asked(1, psys_session_journal::WITHDRAWN)[0].clone();
    assert_eq!(focus(&items(events)).task, "Yes, do it.");
    assert_eq!(focus(&[]), Focus::default());
}

#[test]
fn only_what_the_next_request_carries_counts_as_seen() {
    let text = "a line of a file\n".repeat(40);
    let (a, b) = (r#"{"path":"src/a.rs"}"#, r#"{"path":"src/b.rs"}"#);
    let mut events = Vec::from(asked(1, "go"));
    events.extend([
        replied("", &[("read", a)]),
        got(&format!("read {a}"), &text),
        replied("", &[("read", b)]),
        got(&format!("read {b}"), "short"),
    ]);
    let seen = |events: &[Entry], args: &str| {
        let seen = earlier(&items(events.to_vec()), args);
        seen.iter().map(|e| e.seq).collect::<Vec<_>>()
    };
    assert_eq!(seen(&events, a), [4]);

    // After a change the file is shown as it is, and others stay known.
    for (tool, change) in [
        ("edit", a),
        ("write", r#"{"path":"/work/src/a.rs"}"#),
        ("edit", "{}"),
    ] {
        let mut changed = events.clone();
        changed.extend([replied("", &[(tool, change)]), got("done", "Edited.")]);
        assert!(seen(&changed, a).is_empty(), "{tool} {change}");
        let other = if change == "{}" { vec![] } else { vec![4] };
        assert_eq!(seen(&changed, b), other, "{tool} {change}");
        changed.extend([replied("", &[("read", a)]), got("again", &text)]);
        assert_eq!(seen(&changed, a), [10]);
    }

    // A summary replaces what it covers.
    events.push(Entry::Shortened(psys_types::Shortened {
        cut: 4,
        summary: "A handoff.".into(),
        from: vec![],
        notes: vec![],
        anchors: Default::default(),
        reason: String::new(),
        views: Default::default(),
        marked: true,
    }));
    assert!(seen(&events, a).is_empty());
}

/// Knows an error by its first word.
struct Errors;
impl Outline for Errors {
    fn outline(&self, _: Printed, _: Cancel) -> BoxFuture<'_, Shown> {
        panic!("nobody asks")
    }
    fn telling(&self, log: &str) -> Vec<Range<usize>> {
        let errors = log.match_indices("error");
        errors
            .map(|(at, _)| at..log[at..].find('\n').map_or(log.len(), |end| at + end + 1))
            .collect()
    }
}

#[test]
fn a_cut_log_keeps_its_errors_and_its_end_within_the_limit() {
    let noise = |n: usize| format!("라인 {n} is ordinary\n");
    let mut log: String = (0..400).map(noise).collect();
    log += "error: the first failure\n";
    log += &(400..2000).map(noise).collect::<String>();
    log += "error: the second failure\n";
    log += &(2000..4000).map(noise).collect::<String>();
    let kept = condense(&log, 8 * 1024, Some(&Errors));
    assert!(
        kept.len() <= 8 * 1024 && kept.len() > 7 * 1024,
        "{}",
        kept.len()
    );
    assert!(condensed(&kept));
    for shown in [
        "error: the first failure\n[… ",
        "error: the second failure\n[… ",
    ] {
        assert!(kept.contains(shown), "{kept}");
    }
    assert!(log.ends_with(kept.rsplit_once("out …]\n").unwrap().1));
    assert!(kept.ends_with(&noise(3999)));

    // Without an outline, or without an error, it is the plain end.
    let plain = condense(&log, 8 * 1024, None);
    assert!(log.ends_with(&plain) && !condensed(&plain));
    let calm = log.replace("error", "notice");
    assert!(calm.ends_with(&condense(&calm, 8 * 1024, Some(&Errors))));
    assert_eq!(condense("error: short\n", 8 * 1024, Some(&Errors)), {
        "error: short\n"
    });

    // Whatever the errors are, the limit holds and no character is cut.
    for limit in [0, 1, 100, 300, 1000, 5000] {
        for part in [&log[..], &"error 한글 ".repeat(900), &"error\n".repeat(900)] {
            let kept = condense(part, limit, Some(&Errors));
            assert!(kept.len() <= limit.max(4), "{limit}: {}", kept.len());
        }
    }
}
