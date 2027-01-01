// SPDX-License-Identifier: AGPL-3.0-only
//! Results that repeat lines of the journal, such as those of `look_back`.
use super::*;
use psys_session_journal::{MASKED_ARGUMENTS, WITHDRAWN};
use psys_types::output::LOOK_BACK;

fn asks(id: &str, tool: &str, args: &str) -> Entry {
    Entry::Answer {
        request: 9,
        attempt: 1,
        answer: Answer {
            blocks: vec![Block::Call {
                id: id.into(),
                item_id: None,
                tool: tool.into(),
                args: Json(args.into()),
            }],
            end: Some(Stop::Calls),
            native_stop: None,
        },
    }
}

fn found(id: &str, text: &str, from: Vec<SourceRef>) -> Entry {
    Entry::ToolResult {
        id: id.into(),
        text: text.into(),
        how: How::Done,
        view: 0..usize::MAX,
        from,
        gaps: Vec::new(),
        repeats: Vec::new(),
        files: Vec::new(),
    }
}

fn result(items: &[Item], wanted: &str) -> (String, std::ops::Range<usize>) {
    let mut results = items.iter().filter_map(|item| match &item.event {
        Entry::ToolResult { id, text, view, .. } | Entry::LateTool { id, text, view, .. }
            if id == wanted =>
        {
            Some((text.clone(), view.clone()))
        }
        _ => None,
    });
    results.next().unwrap()
}

#[tokio::test]
async fn a_withdrawal_wipes_slices_of_every_line_it_changes_and_the_words_searched_for() {
    const SAID: &str = "the vault opens with heliotrope-seven every night";
    let dir = Folder::new("quote");
    let db = Sessions::at(&dir.0);
    let mut s = start(&db).await;
    let said = say(&mut s, 2, SAID).await - 1;
    // The model repeated the message as a whole. That line is only scrubbed.
    let echo = Entry::Answer {
        request: 9,
        attempt: 1,
        answer: Answer {
            blocks: vec![Block::Text(format!("You said: {SAID}. Good."))],
            end: Some(Stop::Done),
            native_stop: None,
        },
    };
    let echo = s.record(echo).await.unwrap().seq;
    let kept = say(&mut s, 3, "the lamp is green").await - 1;
    let line = |s: &Session<SessionStore>, seq: u64| {
        s.line_source(&s.items().unwrap()[seq as usize - 1], 0)
    };
    let (words, echo, lamp) = (line(&s, said), line(&s, echo), line(&s, kept));
    let query = r#"{"query":"heliotrope sev"}"#;
    let first = s
        .record_batch(vec![
            asks("words", LOOK_BACK, query),
            found("words", "opens with heliotr", vec![words.clone()]),
        ])
        .await
        .unwrap()[1]
        .seq;
    let second = s
        .record_batch(vec![
            asks("echo", LOOK_BACK, r#"{"seq":15,"offset":20}"#),
            found("echo", "eliotrope-sev", vec![echo]),
        ])
        .await
        .unwrap()[1]
        .seq;
    s.record_batch(vec![
        asks("lamp", LOOK_BACK, r#"{"query":"lamp"}"#),
        found("lamp", "the lamp is green", vec![lamp]),
    ])
    .await
    .unwrap();
    // An unrelated search with other arguments stays as it was.
    s.record_batch(vec![
        asks("other", "read", query),
        found("other", "nothing", vec![]),
    ])
    .await
    .unwrap();
    let views = vec![(first, 2..9), (second, 3..8)];
    let cut = say(&mut s, 4, "go on").await;
    s.record(Entry::Shortened(Shortened {
        views,
        cut,
        summary: "a talk".into(),
        from: vec![],
        notes: vec![],
        anchors: Anchors::default(),
        reason: "budget".into(),
        marked: true,
    }))
    .await
    .unwrap();
    // This one is still under way when the words go.
    s.record(asks("late", LOOK_BACK, r#"{"query":"eliotrope"}"#))
        .await
        .unwrap();
    let fork_at = s.items().unwrap().last().unwrap().seq - 1;
    let copy = db.fork(&key(), fork_at, "copy").await.unwrap();
    s.record(Entry::Withdrawn {
        source: words.clone(),
    })
    .await
    .unwrap();
    s.purge_withdrawals(std::slice::from_ref(&words))
        .await
        .unwrap();
    // Its sources stand, but the text can come from before the sweep.
    let answer = line(&s, kept);
    s.record(found("late", "th heliotrope", vec![answer]))
        .await
        .unwrap();

    let check = |items: &[Item], own: bool| {
        for id in ["words", "echo"] {
            let (text, view) = result(items, id);
            // The projection for readers clears what the file still names.
            assert!(text == WITHDRAWN || text.is_empty(), "{id} {text}");
            assert_eq!(view, 0..text.len());
        }
        if own {
            assert!(!result(items, "late").0.contains("eliotrope"));
        }
        assert_eq!(result(items, "lamp").0, "the lamp is green");
        let mut calls = HashMap::new();
        for item in items {
            match &item.event {
                Entry::Answer { answer, .. } => {
                    for block in &answer.blocks {
                        if let Block::Call { id, args, .. } = block {
                            calls.insert(id.clone(), args.0.clone());
                        }
                    }
                }
                Entry::Shortened(s) if s.marked => assert_eq!(s.views, []),
                _ => {}
            }
        }
        assert_eq!(calls["words"], MASKED_ARGUMENTS);
        assert_eq!(calls["echo"], MASKED_ARGUMENTS);
        assert_eq!(calls["lamp"], r#"{"query":"lamp"}"#);
        assert_eq!(calls["other"], query);
    };
    check(s.items().unwrap(), true);
    let before = s.items().unwrap().to_vec();
    drop(s);
    assert_eq!(resume(&db, &key()).await.items().unwrap(), before);
    check(&db.current(&key()).unwrap().items, true);
    check(&db.current(&copy).unwrap().items, false);
    // Only the words that another tool was given on purpose are left.
    for file in fs::read_dir(dir.journal().parent().unwrap()).unwrap() {
        let raw = fs::read_to_string(file.unwrap().path()).unwrap_or_default();
        assert_eq!(
            raw.matches("eliotrope").count(),
            raw.matches("heliotrope sev").count()
        );
    }
}

#[tokio::test]
async fn a_result_with_sources_is_never_past_evidence_and_old_lines_keep_their_bytes() {
    let dir = Folder::new("quote-past");
    let db = Sessions::at(&dir.0);
    let mut s = start(&db).await;
    let words = s.line_source(&s.items().unwrap()[1], 0);
    s.record_batch(vec![
        asks("a", LOOK_BACK, r#"{"query":"original"}"#),
        found("a", "[seq 2] original", vec![words]),
        asks("b", "read", "{}"),
        found("b", "plain", vec![]),
    ])
    .await
    .unwrap();
    finish(&mut s).await;
    let results: Vec<_> = past_lines(&db, &key().name)
        .await
        .into_iter()
        .filter_map(|line| match line.what {
            What::Did { tool, .. } => Some(tool),
            _ => None,
        })
        .collect();
    assert!(results.contains(&"read".to_owned()));
    assert!(!results.contains(&LOOK_BACK.to_owned()), "{results:?}");
    let lines: Vec<_> = s.read().iter().map(|line| line.0.clone()).collect();
    let of = |text: &str| lines.iter().find(|line| line.contains(text)).unwrap();
    assert!(of("[seq 2] original").contains(r#""from":["#));
    assert!(!of(r#""text":"plain""#).contains("from"));
}

#[tokio::test]
async fn a_marker_in_a_nested_fork_hides_the_line_and_its_quotes_in_every_history() {
    const SAID: &str = "the vault opens with heliotrope-seven every night";
    let dir = Folder::new("quote-nested");
    let db = Sessions::at(&dir.0);
    let mut s = start(&db).await;
    let said = say(&mut s, 2, SAID).await - 1;
    let words = s.line_source(&s.items().unwrap()[said as usize - 1], 0);
    s.record_batch(vec![
        asks("a", LOOK_BACK, r#"{"query":"heliotr"}"#),
        found("a", "with heliotr", vec![words.clone()]),
        // The provider uses the ID again.
        asks("a", LOOK_BACK, r#"{"query":"kept search"}"#),
        found("a", "nothing", vec![]),
    ])
    .await
    .unwrap();
    finish(&mut s).await;
    let end = s.items().unwrap().last().unwrap().seq;
    let child = db.fork(&key(), end, "child").await.unwrap();
    let nested = db.fork(&child, end, "nested").await.unwrap();
    // The process ends before the sweep.
    let mut last = resume(&db, &nested).await;
    last.record(Entry::Withdrawn { source: words })
        .await
        .unwrap();
    drop(last);
    for name in [key(), child, nested] {
        let shown = format!("{:?}", db.history(&name).unwrap());
        assert!(!shown.contains("heliotr"), "{} {shown}", name.name);
        assert!(shown.contains(WITHDRAWN) && shown.contains("original"));
        assert!(shown.contains(&format!("{MASKED_ARGUMENTS:?}")) && shown.contains("kept search"));
    }
}

#[tokio::test]
async fn a_summary_made_from_a_slice_of_an_echo_goes_with_the_echo() {
    const SAID: &str = "the vault opens with heliotrope-seven every night";
    let dir = Folder::new("quote-echo");
    let db = Sessions::at(&dir.0);
    let mut s = start(&db).await;
    let said = say(&mut s, 2, SAID).await - 1;
    let words = s.line_source(&s.items().unwrap()[said as usize - 1], 0);

    // Another conversation only repeats the words, and withdraws nothing.
    let other = SessionKey {
        name: "other".into(),
        ..key()
    };
    let opened = s.items().unwrap()[0].event.clone();
    let store = db.create(&other).unwrap();
    let gate = Gate::new(Box::new(Deny));
    let mut t = Session::open(other.clone(), RunId(1), &gate, store)
        .await
        .unwrap();
    t.record(match opened {
        Entry::Opened(mut o) => {
            o.affinity = other.clone();
            Entry::Opened(o)
        }
        _ => unreachable!(),
    })
    .await
    .unwrap();
    let echo = Entry::Answer {
        request: 9,
        attempt: 1,
        answer: Answer {
            blocks: vec![Block::Text(format!("Noted: {SAID}."))],
            end: Some(Stop::Done),
            native_stop: None,
        },
    };
    let echo = t.record(echo).await.unwrap().clone();
    let from = vec![t.line_source(&echo, 0)];
    let result = t
        .record_batch(vec![
            asks("a", LOOK_BACK, "{}"),
            found("a", "with heliotr", from),
        ])
        .await
        .unwrap()[1]
        .clone();
    let result_line = t.line_source(&result, 0);
    let handoff = |cut| {
        Entry::Shortened(Shortened {
            views: vec![],
            cut,
            summary: "It starts with heliotr.".into(),
            from: vec![],
            notes: vec![],
            anchors: Anchors::default(),
            reason: "budget".into(),
            marked: true,
        })
    };
    t.record(handoff(result.seq)).await.unwrap();
    let progress = Entry::RebuildProgress {
        target: result.seq + 1,
        upto: result.seq,
        summary: "It starts with heliotr.".into(),
        from: vec![],
    };
    t.record(progress).await.unwrap();
    drop(t);

    let withdrawn = Entry::Withdrawn {
        source: words.clone(),
    };
    s.record(withdrawn).await.unwrap();
    for _ in 0..2 {
        s.purge_withdrawals(std::slice::from_ref(&words))
            .await
            .unwrap();
        for file in fs::read_dir(dir.journal().parent().unwrap()).unwrap() {
            let raw = fs::read_to_string(file.unwrap().path()).unwrap_or_default();
            assert!(!raw.contains("heliotr"), "{raw}");
        }
        // The summary names what it lost, so the next request rebuilds it.
        let items = db.entries(&other).unwrap().items;
        let marks = |item: &&Item| matches!(&item.event, Entry::Withdrawn { source } if *source == result_line);
        assert_eq!(items.iter().filter(marks).count(), 1);
        assert!(items.iter().any(|item| matches!(&item.event,
            Entry::Shortened(s) if s.from.contains(&result_line))));
    }
}

fn gapped(items: &[Item], wanted: &str) -> (String, Vec<std::ops::Range<usize>>) {
    let mut results = items.iter().filter_map(|item| match &item.event {
        Entry::ToolResult { id, text, gaps, .. } | Entry::LateTool { id, text, gaps, .. }
            if id == wanted =>
        {
            Some((text.clone(), gaps.clone()))
        }
        _ => None,
    });
    results.next().unwrap()
}

fn with_gaps(mut result: Entry, at: Vec<std::ops::Range<usize>>) -> Entry {
    if let Entry::ToolResult { gaps, .. } = &mut result {
        *gaps = at;
    }
    result
}

#[tokio::test]
#[expect(clippy::single_range_in_vec_init, reason = "a list of one gap")]
async fn gaps_survive_a_reopen_and_a_result_without_any_keeps_its_old_line() {
    let dir = Folder::new("gaps");
    let db = Sessions::at(&dir.0);
    let mut s = start(&db).await;
    s.record_batch(vec![
        asks("plain", "read", "{}"),
        found("plain", "0123456789", vec![]),
        asks("folded", "read", "{}"),
        // Out of order and past the end. The writer settles both.
        with_gaps(found("folded", "0123456789", vec![]), vec![7..99, 2..4]),
    ])
    .await
    .unwrap();
    // A result that comes after its placeholder keeps them as well.
    let mut both = asks("late", "read", "{}");
    if let (Entry::Answer { answer, .. }, Entry::Answer { answer: other, .. }) =
        (&mut both, asks("next", "read", "{}"))
    {
        answer.blocks.extend(other.blocks);
    }
    let question = Entry::Question {
        why: psys_types::QuestionWhy::Permission,
        id: psys_types::QuestionId(90),
        call_id: "late".into(),
        call: Call {
            act: Act {
                id: 2,
                rev: 0,
                kind: Kind::Read,
            },
            tool: "read".into(),
            args: "{}".into(),
        },
    };
    s.record_batch(vec![
        both,
        question,
        found("next", "next", vec![]),
        with_gaps(found("late", "abcdef", vec![]), vec![1..3]),
    ])
    .await
    .unwrap();
    let lines: Vec<_> = s.read().iter().map(|line| line.0.clone()).collect();
    let line = |id: &str| {
        let id = format!(r#""id":"{id}""#);
        let mut results = lines.iter().filter(|line| line.contains("tool_result"));
        results.find(|line| line.contains(&id)).unwrap()
    };
    let plain = line("plain");
    assert!(!plain.contains("gaps"), "{plain}");
    assert!(line("folded").contains(r#""gaps":[[2,4],[7,10]]"#));
    let items = s.items().unwrap().to_vec();
    assert!(matches!(
        items.last().unwrap().event,
        Entry::LateTool { .. }
    ));
    drop(s);
    let entries = db.entries(&key()).unwrap().items;
    assert_eq!(entries, items);
    assert_eq!(gapped(&entries, "plain").1, []);
    assert_eq!(gapped(&entries, "folded").1, [2..4, 7..10]);
    assert_eq!(gapped(&entries, "late").1, [1..3]);
    // Recall may repeat what a gap hides, so only the rest counts as shown.
    let shown = db.shown(&key()).unwrap().lines;
    let ranges: Vec<_> = shown.into_iter().map(|(_, range)| range).collect();
    assert!(ranges.contains(&(0..2)) && ranges.contains(&(4..7)));
    assert!(ranges.contains(&(0..1)) && ranges.contains(&(3..6)));
}

#[tokio::test]
#[expect(clippy::single_range_in_vec_init, reason = "a list of one gap")]
async fn a_withdrawal_moves_gaps_with_the_text_and_clears_them_with_a_quote() {
    const SAID: &str = "the vault opens with heliotrope-seven every night";
    let dir = Folder::new("gap-sweep");
    let db = Sessions::at(&dir.0);
    let mut s = start(&db).await;
    let said = say(&mut s, 2, SAID).await - 1;
    let source = s.line_source(&s.items().unwrap()[said as usize - 1], 0);
    let text = format!("start hidden-a {SAID} middle hidden-b end");
    let at = |part: &str| {
        let start = text.find(part).unwrap();
        start..start + part.len()
    };
    s.record_batch(vec![
        asks("copy", "read", "{}"),
        with_gaps(
            found("copy", &text, vec![]),
            // The second one covers a part of the withdrawn words.
            vec![at("hidden-a"), at("heliotrope"), at("hidden-b")],
        ),
        asks("quote", LOOK_BACK, "{}"),
        with_gaps(
            found("quote", "opens with heliotr", vec![source.clone()]),
            vec![2..4],
        ),
    ])
    .await
    .unwrap();
    s.record(Entry::Withdrawn {
        source: source.clone(),
    })
    .await
    .unwrap();
    s.purge_withdrawals(std::slice::from_ref(&source))
        .await
        .unwrap();
    let items = s.items().unwrap().to_vec();
    let (text, gaps) = gapped(&items, "copy");
    assert!(!text.contains("heliotrope"), "{text}");
    let hidden: Vec<_> = gaps.iter().map(|gap| &text[gap.clone()]).collect();
    assert_eq!(hidden, ["hidden-a", "hidden-b"]);
    assert_eq!(gapped(&items, "quote"), (WITHDRAWN.into(), vec![]));
    // The clean file still opens, and hides the quote everywhere else.
    drop(s);
    assert_eq!(gapped(&db.entries(&key()).unwrap().items, "quote").1, []);
}

#[tokio::test]
async fn repeats_survive_a_reopen_and_go_with_what_the_writer_changes() {
    let repeat = |range: std::ops::Range<usize>, at| psys_types::Repeat { range, of: 4, at };
    let repeated = |mut result: Entry, all: Vec<psys_types::Repeat>| {
        if let Entry::ToolResult { gaps, repeats, .. } = &mut result {
            *gaps = all.iter().map(|repeat| repeat.range.clone()).collect();
            *repeats = all;
        }
        result
    };
    let dir = Folder::new("repeats");
    let db = Sessions::at(&dir.0);
    let mut s = start(&db).await;
    s.record_batch(vec![
        asks("first", "read", "{}"),
        found("first", "0123456789", vec![]),
        asks("again", "read", "{}"),
        // The second one ends past the text, so it is no exact copy any more.
        repeated(
            found("again", "x0123456789", vec![]),
            vec![repeat(3..6, 2), repeat(8..40, 7)],
        ),
    ])
    .await
    .unwrap();
    let lines: Vec<_> = s.read().iter().map(|line| line.0.clone()).collect();
    let of = |id: &str| {
        let id = format!(r#""id":"{id}""#);
        let mut results = lines.iter().filter(|line| line.contains("tool_result"));
        results.find(|line| line.contains(&id)).unwrap()
    };
    assert!(!of("first").contains("repeats"));
    assert!(
        of("again").contains(r#""repeats":[[3,6,4,2]]"#),
        "{}",
        of("again")
    );
    let items = s.items().unwrap().to_vec();
    drop(s);
    let entries = db.entries(&key()).unwrap().items;
    assert_eq!(entries, items);
    let kept = entries.iter().find_map(|item| match &item.event {
        Entry::ToolResult {
            id, gaps, repeats, ..
        } if id == "again" => Some((gaps, repeats)),
        _ => None,
    });
    let (gaps, repeats) = kept.unwrap();
    assert_eq!(*repeats, [repeat(3..6, 2)]);
    // What is no repetition is shown again and not hidden for good.
    assert_eq!(gaps.len(), 1);
}
