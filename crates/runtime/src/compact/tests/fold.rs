// SPDX-License-Identifier: AGPL-3.0-only
use crate::compact::fold::{Fold, FoldError, Step};
use psys_types::*;
use std::{
    env,
    io::{BufRead, BufReader, Read, Write},
    process::{Command, Stdio},
};

fn source(id: &str) -> SourceRef {
    SourceRef {
        id: id.into(),
        revision: 1,
    }
}
fn line(seq: u64, event: Entry) -> Item {
    Item {
        seq,
        revision: 1,
        at: At(0),
        run: RunId(1),
        event,
    }
}
fn note(id: &str) -> Note {
    Note {
        text: format!("note {id}"),
        from: vec![source(id)],
        seen: Seen::ModelOnly,
    }
}

#[test]
fn oversized_tool_group_after_checkpoint_restart() {
    let text = format!("skip{}", "界".repeat(5000));
    let mut log = vec![
        line(1, Entry::Note("keep".into(), note("a"))),
        line(2, Entry::Note("remove".into(), note("gone"))),
        line(
            3,
            Entry::Answer {
                request: 1,
                attempt: 1,
                answer: Answer {
                    blocks: vec![Block::Call {
                        id: "big".into(),
                        item_id: None,
                        tool: "read".into(),
                        args: Json("{}".into()),
                    }],
                    end: Some(Stop::Calls),
                    native_stop: None,
                },
            },
        ),
        line(
            4,
            Entry::ToolResult {
                id: "big".into(),
                how: How::Done,
                view: 4..text.len(),
                text: text.clone(),
                from: vec![],
                gaps: Vec::new(),
                repeats: Vec::new(),
                files: Vec::new(),
            },
        ),
        line(5, Entry::Note("next".into(), note("b"))),
        line(
            6,
            Entry::Shortened(Shortened {
                cut: 5,
                views: vec![],
                summary: "old".into(),
                from: vec![source("gone")],
                notes: vec![],
                anchors: Anchors::default(),
                reason: "manual".into(),
                marked: false,
            }),
        ),
        line(
            7,
            Entry::Withdrawn {
                source: source("gone"),
            },
        ),
    ];
    let cost = |item: &Item| match &item.event {
        Entry::ToolResult { view, .. } => view.len() as u64 + 5,
        _ => 10,
    };
    let saved = {
        let fold = Fold::new(&log, &[], cost).unwrap();
        let Step::Ask(piece) = fold.resume(None, 128, |s| s.len() as u64).unwrap() else {
            panic!()
        };
        assert_eq!(piece.items().collect::<Vec<_>>(), [1]);
        piece.finish("keep VIOLET-59".into(), &[]).unwrap()
    };
    log.push(line(8, saved));
    let fold = Fold::new(&log, &[], cost).unwrap();
    let Step::Ask(piece) = fold
        .resume(Some(&log[7].event), 128, |s| s.len() as u64)
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(piece.previous(), Some("keep VIOLET-59"));
    assert_eq!(piece.items().collect::<Vec<_>>(), [3, 4]);
    assert_eq!(fold.groups().collect::<Vec<_>>(), [&[1][..], &[3, 4], &[5]]);
    assert_eq!(
        crate::compact::fold::surviving_groups(&log, 5, &[]).unwrap(),
        [vec![1], vec![3, 4], vec![5]]
    );
    let [(seq, range)] = piece.views() else {
        panic!()
    };
    assert_eq!(*seq, 4);
    assert_eq!(range.start, 4);
    assert!(!text[range.clone()].is_empty());
    assert!(
        range.len() + 15 + piece.previous().unwrap().len() + piece.notice().unwrap().len() <= 128
    );
    let before = range.len();
    let piece = piece.too_long().unwrap();
    assert!(piece.views()[0].1.len() < before);
    let saved = piece.finish("next handoff".into(), &[]).unwrap();
    let Step::Ask(tail) = fold.resume(Some(&saved), 128, |s| s.len() as u64).unwrap() else {
        panic!()
    };
    assert!(tail.previous().unwrap().contains("shortened"));
    assert_eq!(tail.items().collect::<Vec<_>>(), [5]);
    let last = tail.finish("complete".into(), &[]).unwrap();
    let Step::Done(done) = fold.resume(Some(&last), 128, |s| s.len() as u64).unwrap() else {
        panic!()
    };
    assert_eq!(done.from, [source("a"), source("b")]);
    assert_eq!(done.summary, "complete\n[Tool results shortened]");
    assert!(matches!(
        fold.resume(Some(&log[7].event), 40, |s| s.len() as u64),
        Err(FoldError::TooLong { first: 3 })
    ));
    let Step::Ask(mut retry) = fold
        .resume(Some(&log[7].event), 128, |s| s.len() as u64)
        .unwrap()
    else {
        panic!()
    };
    while !retry.views()[0].1.is_empty() {
        let len = retry.views()[0].1.len();
        retry = retry.too_long().unwrap();
        assert!(retry.views()[0].1.len() < len);
    }
    assert!(matches!(
        retry.too_long(),
        Err(FoldError::TooLong { first: 3 })
    ));
    assert!(
        matches!(&log[3].event,Entry::ToolResult{text:t,view,..} if t==&text && view==&(4..text.len()))
    );
}
#[test]
fn protected_batch_survives_overflow_then_withdrawal() {
    use crate::compact::{Budget, Error, Trigger, plan, recover};
    let call = |id: &str| Block::Call {
        id: id.into(),
        item_id: None,
        tool: "read".into(),
        args: Json("{}".into()),
    };
    let text = "界".repeat(50000);
    let mut items = vec![
        line(1, Entry::Note("before".into(), note("gone"))),
        line(
            2,
            Entry::Answer {
                request: 1,
                attempt: 1,
                answer: Answer {
                    blocks: vec![call("a"), call("b")],
                    end: Some(Stop::Calls),
                    native_stop: None,
                },
            },
        ),
        line(
            3,
            Entry::Question {
                why: QuestionWhy::Permission,
                id: QuestionId(9),
                call_id: "a".into(),
                call: Call {
                    act: Act {
                        id: 0,
                        rev: 1,
                        kind: Kind::Read,
                    },
                    tool: "read".into(),
                    args: "{}".into(),
                },
            },
        ),
        line(4, Entry::Pending { id: "a".into() }),
        line(
            5,
            Entry::ToolResult {
                id: "b".into(),
                view: 0..text.len(),
                text: text.clone(),
                how: How::Unknown,
                from: vec![],
                gaps: Vec::new(),
                repeats: Vec::new(),
                files: Vec::new(),
            },
        ),
        line(6, Entry::Note("after".into(), note("safe"))),
    ];
    let plan = plan(
        &items,
        (Budget::new(200_000), Trigger::Automatic { used: 199_000 }),
        |i| if i.seq == 5 { 150_000 } else { 10 },
    )
    .unwrap()
    .unwrap();
    let expected = plan.views().to_vec();
    // An unknown outcome keeps its end, at a whole character.
    assert_eq!(expected, [(5, 145_905..150_000)]);
    let cut = plan.finish(Some("keep VIOLET-59".into()), vec![]).unwrap();
    assert_eq!(cut.views, expected);
    assert_eq!(cut.anchors.open_calls, ["a"]);
    assert_eq!(cut.anchors.unanswered_questions, [9]);
    assert_eq!(cut.anchors.unknown_outcomes, ["b"]);
    items.push(line(7, Entry::Shortened(cut.clone())));
    assert!(
        matches!(&items[4].event,Entry::ToolResult{view,text:t,..} if t==&text && view.end==text.len())
    );
    items.push(line(
        8,
        Entry::Withdrawn {
            source: source("gone"),
        },
    ));
    assert!(matches!(
        recover(&items, None, |_| 0),
        Err(Error::RebuildRequired)
    ));
    let fold = Fold::new(&items, &[], |_| 1).unwrap();
    let Step::Ask(piece) = fold.resume(None, 3, |_| 0).unwrap() else {
        panic!()
    };
    assert_eq!(piece.items().collect::<Vec<_>>(), [2, 4, 5]);
    let saved = piece.finish("clean".into(), &[]).unwrap();
    let Step::Done(clean) = fold.resume(Some(&saved), 3, |_| 1).unwrap() else {
        panic!()
    };
    assert_eq!(clean.anchors, cut.anchors);
    assert_eq!(clean.views, cut.views);
    let mut reused = items.clone();
    reused.push(line(
        9,
        Entry::Answer {
            request: 2,
            attempt: 1,
            answer: Answer {
                blocks: vec![call("b")],
                end: Some(Stop::Calls),
                native_stop: None,
            },
        },
    ));
    reused.push(line(
        10,
        Entry::ToolResult {
            id: "b".into(),
            view: 7..6007,
            text: "n".repeat(6007),
            how: How::Done,
            from: vec![],
            gaps: Vec::new(),
            repeats: Vec::new(),
            files: Vec::new(),
        },
    ));
    let rebuilt = Fold::new(&reused, &[], |_| 1).unwrap();
    let Step::Done(next) = rebuilt.resume(Some(&saved), 3, |_| 1).unwrap() else {
        panic!()
    };
    // Rebuilding keeps the existing range without transferring it to the new result.
    assert_eq!(next.views, [(5, 145_905..150_000)]);
    drop(rebuilt);
    reused.push(line(11, Entry::Shortened(next)));
    let retry = recover(&reused, None, |_| 0).unwrap();
    assert_eq!(retry.views(), [(5, 145_905..150_000), (10, 7..4103)]);
    let replacement = retry.finish(Err(ModelError::TooLong), vec![]).unwrap();
    assert_eq!(replacement.views, [(5, 145_905..150_000), (10, 7..4103)]);
    assert!(clean.summary.contains("a"));
    drop(fold);
    items.push(line(9, Entry::Shortened(clean)));
    let local = recover(&items, None, |_| 0)
        .unwrap()
        .finish(Err(ModelError::TooLong), vec![])
        .unwrap();
    assert!(local.summary.starts_with("clean"));
    items.push(line(10, Entry::Shortened(local)));
    assert!(matches!(
        recover(&items, None, |_| 0),
        Err(Error::StillTooLong)
    ));
}
fn originals() -> Vec<Item> {
    let mut log: Vec<_> = (1..=24)
        .map(|seq| {
            line(
                seq,
                Entry::Note(
                    "context".into(),
                    note(match seq {
                        1 => "a",
                        2 => "gone",
                        _ => "b",
                    }),
                ),
            )
        })
        .collect();
    log.push(line(
        25,
        Entry::Shortened(Shortened {
            cut: 24,
            views: vec![],
            summary: "tainted".into(),
            from: vec![source("gone")],
            notes: vec![note("gone"), note("kept")],
            anchors: Anchors::default(),
            reason: "manual".into(),
            marked: false,
        }),
    ));
    log.push(line(
        26,
        Entry::Withdrawn {
            source: source("gone"),
        },
    ));
    log
}

#[test]
fn withdrawal_discards_inflight_answer_and_previous_checkpoint() {
    let items = originals();
    let fold = Fold::new(&items, &[], |_| 3).unwrap();
    let Step::Ask(first) = fold.resume(None, 10, |_| 1).unwrap() else {
        panic!()
    };
    assert_eq!(first.items().collect::<Vec<_>>(), [1, 3, 4]);
    let saved = first.finish("uses a".into(), &[]).unwrap();
    assert!(matches!(&saved,Entry::RebuildProgress{from,..} if from==&[source("a"),source("b")]));
    let Step::Ask(second) = fold.resume(Some(&saved), 10, |_| 1).unwrap() else {
        panic!()
    };
    let other = [SourceRef {
        id: "a".into(),
        revision: 2,
    }];
    let changed = Fold::new(&items, &other, |_| 3).unwrap();
    let Step::Ask(valid) = changed.resume(Some(&saved), 10, |_| 1).unwrap() else {
        panic!()
    };
    assert_eq!(valid.previous(), Some("uses a"));
    assert!(valid.finish("still valid".into(), &other).is_ok());
    let fallen = [source("a")];
    assert_eq!(
        second.finish("stale".into(), &fallen),
        Err(FoldError::Withdrawn)
    );
    let clean = Fold::new(&items, &fallen, |_| 3).unwrap();
    let Step::Ask(again) = clean.resume(Some(&saved), 10, |_| panic!()).unwrap() else {
        panic!()
    };
    assert_eq!(again.previous(), None);
    assert_eq!(again.items().collect::<Vec<_>>(), [3, 4, 5]);
    assert_eq!(
        match again.finish("clean".into(), &fallen).unwrap() {
            Entry::RebuildProgress { from, .. } => from,
            _ => panic!(),
        },
        [source("b")]
    );
}

#[test]
fn refusal_reduces_piece_without_skipping_the_rejected_suffix() {
    let log = originals();
    let fold = Fold::new(&log, &[], |_| 4).unwrap();
    let Step::Ask(first) = fold.resume(None, 16, |_| 0).unwrap() else {
        panic!()
    };
    assert_eq!(first.items().collect::<Vec<_>>(), [1, 3, 4, 5]);
    let smaller = first.too_long().unwrap();
    assert_eq!(smaller.items().collect::<Vec<_>>(), [1, 3]);
    let saved = smaller.finish("subtotal".into(), &[]).unwrap();
    let Step::Ask(next) = fold.resume(Some(&saved), 16, |s| s.len() as u64).unwrap() else {
        panic!()
    };
    assert_eq!(next.items().collect::<Vec<_>>(), [4, 5]);
    assert!(matches!(
        next.too_long().unwrap().too_long(),
        Err(FoldError::TooLong { first: 4 })
    ));
    assert!(matches!(
        fold.resume(None, 3, |_| 0),
        Err(FoldError::TooLong { first: 1 })
    ));
}

fn worker(cursor: &str) {
    let saved = if cursor.is_empty() {
        None
    } else {
        let (upto, summary) = cursor.split_once(':').unwrap();
        Some(Entry::RebuildProgress {
            target: 25,
            upto: upto.parse().unwrap(),
            summary: summary.into(),
            from: vec![source("a"), source("b")],
        })
    };
    let log = originals();
    let fold = Fold::new(&log, &[], |_| 3).unwrap();
    match fold.resume(saved.as_ref(), 10, |_| 2).unwrap() {
        Step::Ask(piece) => {
            let prior: u64 = piece.previous().unwrap_or("0").parse().unwrap();
            let sum = prior + piece.items().sum::<u64>();
            let progress = piece.finish(sum.to_string(), &[]).unwrap();
            let Entry::RebuildProgress {
                target,
                from,
                upto,
                summary,
            } = progress
            else {
                panic!()
            };
            assert_eq!(from, [source("a"), source("b")]);
            assert_eq!(target, 25);
            println!("SAVE {upto}:{summary}");
        }
        Step::Done(s) => {
            assert_eq!(s.summary, "298");
            assert_eq!(s.notes, [note("kept")]);
            assert_eq!(s.from, [source("a"), source("b")]);
            println!("DONE");
            return;
        }
    }
    std::io::stdout().flush().unwrap();
    std::io::stdin().read_exact(&mut [0]).unwrap();
}

#[test]
fn resume_after_process_death_at_every_piece() {
    if let Ok(cursor) = env::var("FOLD_TEST_CURSOR") {
        worker(&cursor);
        return;
    }
    let mut cursor = String::new();
    for expected in [4, 6, 8, 10, 12, 14, 16, 18, 20, 22, 24, 0] {
        let mut child = Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "compact::tests::fold::resume_after_process_death_at_every_piece",
                "--nocapture",
            ])
            .env("FOLD_TEST_CURSOR", &cursor)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut pipe = BufReader::new(child.stdout.take().unwrap());
        let marker = (&mut pipe)
            .lines()
            .map(Result::unwrap)
            .find(|s| s.contains("SAVE ") || s.contains("DONE"));
        if let Some((_, value)) = marker.as_deref().and_then(|s| s.split_once("SAVE ")) {
            child.kill().unwrap();
            let status = child.wait().unwrap();
            assert!(!status.success());
            #[cfg(unix)]
            {
                use std::os::unix::process::ExitStatusExt;
                assert_eq!(status.signal(), Some(9));
            }
            cursor = value.to_string();
            assert!(cursor.starts_with(&format!("{expected}:")));
        } else {
            assert!(child.wait().unwrap().success());
            assert!(marker.unwrap().contains("DONE"));
            assert_eq!(expected, 0);
        }
    }
}

#[test]
fn a_missing_summary_cursor_does_not_silently_skip_the_originals() {
    use crate::compact::{Budget, Error, Trigger, plan, recover};
    let mut items = originals();
    items.retain(|i| i.seq != 24);
    items.pop(); // No withdrawal. Only the cut is invalid.
    assert!(matches!(
        plan(
            &items,
            (Budget::new(100_000), Trigger::Manual { focus: "" }),
            |_| 1
        ),
        Err(Error::InvalidHistory)
    ));
    assert!(matches!(
        recover(&items, None, |_| 1),
        Err(Error::InvalidHistory)
    ));
    assert!(matches!(
        Fold::new(&items, &[], |_| 1),
        Err(FoldError::Policy(Error::InvalidHistory))
    ));
}
