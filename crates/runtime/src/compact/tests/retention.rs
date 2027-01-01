// SPDX-License-Identifier: AGPL-3.0-only
use crate::compact::fold::{Fold, Step};
use crate::compact::{
    Budget, Error, Reduction, RetentionScore, Trigger, Unfinished, keep_unfinished, plan,
    retain_unfinished,
};
use psys_types::*;

fn item(seq: u64, event: Entry) -> Item {
    Item {
        seq,
        revision: 1,
        at: At(0),
        run: RunId(1),
        event,
    }
}

fn source() -> SourceRef {
    SourceRef {
        id: "review".into(),
        revision: 3,
    }
}

fn note(seq: u64) -> Item {
    item(
        seq,
        Entry::Note(
            "review".into(),
            Note {
                text: format!("review {seq}"),
                seen: Seen::ModelOnly,
                from: vec![source()],
            },
        ),
    )
}

fn history() -> Vec<Item> {
    vec![
        note(1),
        item(
            2,
            Entry::Answer {
                request: 1,
                attempt: 1,
                answer: Answer {
                    blocks: vec![Block::Call {
                        id: "verify".into(),
                        item_id: None,
                        tool: "read".into(),
                        args: Json("{}".into()),
                    }],
                    end: Some(Stop::Calls),
                    native_stop: None,
                },
            },
        ),
        item(
            4,
            Entry::ToolResult {
                id: "verify".into(),
                how: How::Done,
                text: "ok".into(),
                view: 0..2,
                from: vec![],
                gaps: Vec::new(),
                repeats: Vec::new(),
                files: Vec::new(),
            },
        ),
        note(5),
        note(6),
    ]
}

fn reduce(items: &[Item]) -> Reduction {
    let budget = Budget {
        window: 100,
        reserve: 20,
        recent: 10,
    };
    plan(items, (budget, Trigger::Automatic { used: 81 }), |_| 10)
        .unwrap()
        .unwrap()
}

fn finish(r: Reduction) -> Shortened {
    r.finish(Some("No work left.".into()), vec![]).unwrap()
}

fn review() -> Unfinished {
    Unfinished {
        obligation: "Collect second review".into(),
        evidence: "Only ticket 73 arrived".into(),
        from: vec![source()],
        hold: true,
    }
}

#[test]
fn advisory_scores_cover_only_dropped_visible_exchanges_and_never_change_the_cut() {
    let mut items = history();
    let r = reduce(&items);
    assert_eq!(r.candidates()[1].lines, [2, 4]);
    assert_eq!(r.candidates()[1].tokens, 20);
    assert_eq!(
        r.score_retention(|c| match c.first {
            1 => Some(101),
            2 => Some(100),
            _ => None,
        }),
        [RetentionScore {
            first: 2,
            value: 100
        }]
    );
    assert_eq!(finish(r), finish(reduce(&items)));

    items[2].event = Entry::Pending {
        id: "verify".into(),
    };
    let r = reduce(&items);
    assert_eq!(
        r.candidates().iter().map(|c| c.first).collect::<Vec<_>>(),
        [1, 5]
    );
    assert_eq!(finish(r).anchors.open_calls, ["verify"]);
}

#[test]
fn a_zero_score_and_an_incorrect_handoff_cannot_erase_unfinished_work() {
    let mut items = history();
    let r = reduce(&items);
    assert_eq!(r.score_retention(|_| Some(0)).len(), 3);
    let mut shortened = finish(r);
    retain_unfinished(&mut shortened, [review()], 10, |_| 10).unwrap();
    assert_eq!(shortened.cut, 5);
    let kept = &shortened.notes[0];
    assert_eq!(kept.seen, Seen::ModelOnly);
    assert_eq!(kept.from, [source()]);
    assert!(kept.text.contains("Collect second review"));
    assert!(kept.text.contains("Only ticket 73 arrived"));
    items.push(item(7, Entry::Shortened(shortened.clone())));
    items.push(note(8));
    let next = reduce(&items);
    assert_eq!(next.candidates()[0].lines, [6]);
    let mut next = finish(next);
    retain_unfinished(&mut next, [review()], 10, |_| 10).unwrap();
    assert_eq!(next.notes, shortened.notes);
    items.push(item(9, Entry::Withdrawn { source: source() }));
    assert!(matches!(
        plan(
            &items,
            (Budget::new(40000), Trigger::Manual { focus: "" }),
            |_| 10
        ),
        Err(Error::RebuildRequired)
    ));
}

#[test]
fn invalid_or_over_budget_obligations_never_partially_attach() {
    let mut r = finish(reduce(&history()));
    assert_eq!(
        retain_unfinished(&mut r, [review(), review()], 15, |_| 10),
        Err(Error::InvalidBudget)
    );
    let mut invalid = review();
    invalid.from[0].revision += 1;
    assert_eq!(
        retain_unfinished(&mut r, [invalid], 10, |_| 10),
        Err(Error::InvalidHistory)
    );
    assert!(r.notes.is_empty());
}

#[test]
fn rebuilding_after_withdrawal_keeps_only_independent_obligations() {
    let mut items = history();
    let mut r = finish(reduce(&items));
    let independent = Unfinished {
        obligation: "Notify the coordinator".into(),
        evidence: "Journal message 12".into(),
        from: vec![],
        hold: true,
    };
    retain_unfinished(&mut r, [review(), independent], 20, |_| 10).unwrap();
    items.push(item(7, Entry::Shortened(r)));
    items.push(item(8, Entry::Withdrawn { source: source() }));
    let fold = Fold::new(&items, &[], |_| 1).unwrap();
    let Step::Ask(piece) = fold.resume(None, 20, |_| 1).unwrap() else {
        panic!()
    };
    let saved = piece.finish("Clean handoff".into(), &[]).unwrap();
    let Step::Done(clean) = fold.resume(Some(&saved), 20, |_| 1).unwrap() else {
        panic!()
    };
    assert_eq!(clean.notes.len(), 1);
    assert!(clean.notes[0].text.contains("Notify the coordinator"));
    assert!(clean.notes[0].text.contains("Journal message 12"));
}

#[test]
fn a_long_list_is_counted_and_never_fails_the_cut() {
    let task = |n: usize| Unfinished {
        obligation: format!("task {n}"),
        evidence: String::new(),
        from: vec![source()],
        hold: true,
    };
    for (room, chars, kept) in [
        (1_000, 1_000, 5),
        (1_000, 100, 2),
        (20, 1_000, 1),
        (0, 0, 0),
    ] {
        let mut r = finish(reduce(&history()));
        keep_unfinished(&mut r, (0..5).map(task).collect(), room, chars);
        let sourced = r.notes.iter().filter(|n| n.from == [source()]).count();
        assert_eq!(sourced, kept, "{room} {chars}");
        assert_eq!(r.notes.len(), kept + usize::from(kept < 5));
        if kept < 5 {
            let last = &r.notes.last().unwrap().text;
            assert!(last.starts_with(&format!("{} more", 5 - kept)), "{last}");
        }
    }
}
