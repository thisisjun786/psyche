// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::mind::claim::Visibility;
use crate::mind::recall::deadlines::{Date, Deadlines, Exception, Missing, PendingReminder};
use crate::ontology::{
    self, Binding, Consumer, Graph, Postgres, Projection, ReadId, Resolution, Uses,
};
use std::collections::BTreeSet;

fn date(day: i64) -> Date {
    Date {
        due: Moment(day),
        exception: None,
        start: Missing::Unbounded,
        end: Missing::Unbounded,
    }
}

fn special(day: i64) -> Date {
    Date {
        exception: Some(Exception { revision: 7, of: 1 }),
        ..date(day)
    }
}

fn fact(id: u64, start: Option<i64>, end: Option<i64>) -> Claim {
    let mut row = claim(id, "Deadline");
    row.held = Span {
        from: start.map(Moment),
        to: end.map(Moment),
    };
    row
}

#[test]
fn apply_revision_dates_at_valid_and_known_boundaries() {
    let mut correction = fact(3, None, None);
    correction.learned_at = Moment(50);
    let view = load(
        vec![],
        vec![
            (1, fact(1, None, None)),
            (2, fact(2, Some(10), Some(20))),
            (3, correction),
        ],
    );
    // The correcting claim and the decision both arrive on the 50th tick.
    let dates = BTreeMap::from([(1, date(18)), (2, special(21)), (3, date(17))]);
    let deadlines = Deadlines {
        owner: &owner("a"),
        dates: &dates,
    };
    decide(&view, 1, 3, Standing::Replaces(Why::Corrected), None);
    for (known, revision, expected) in [
        (1, 7, [18; 4]),
        (2, 7, [18, 21, 21, 18]),
        (2, 8, [18; 4]),
        (50, 7, [17, 21, 21, 17]),
        (50, 8, [17; 4]),
    ] {
        for (day, due) in [9, 10, 19, 20].into_iter().zip(expected) {
            let answer =
                run(deadlines.resolve(&view, revision, Moment(day), Some(Moment(known)))).unwrap();
            assert_eq!(
                answer.known(),
                Some(Moment(due)),
                "{known} {revision} {day}"
            );
        }
    }
}

#[test]
fn invalid_periods_and_exception_cycles_are_rejected() {
    for end in [9, 10] {
        let view = load(vec![], vec![(1, fact(1, Some(10), Some(end)))]);
        let dates = BTreeMap::from([(1, date(18))]);
        let deadlines = Deadlines {
            owner: &owner("a"),
            dates: &dates,
        };
        assert!(run(deadlines.resolve(&view, 7, Moment(10), None)).is_err());
    }
    let view = load(
        vec![],
        vec![(1, fact(1, None, None)), (2, fact(2, None, None))],
    );
    for of in [1, 2] {
        let cycle = Date {
            exception: Some(Exception { revision: 7, of }),
            ..date(18)
        };
        let dates = BTreeMap::from([(1, cycle), (2, special(21))]);
        let deadlines = Deadlines {
            owner: &owner("a"),
            dates: &dates,
        };
        assert!(run(deadlines.resolve(&view, 7, Moment(10), None)).is_err());
    }
}

#[test]
fn only_uncertainty_that_can_change_the_answer_defers_it() {
    let view = load(
        vec![],
        vec![
            (1, fact(1, None, None)),
            (2, fact(2, None, Some(20))),
            (3, fact(3, Some(30), None)),
        ],
    );
    let mut dates = BTreeMap::from([
        (1, date(18)),
        (
            2,
            Date {
                start: Missing::Uncertain,
                ..special(21)
            },
        ),
        (
            3,
            Date {
                end: Missing::Uncertain,
                ..special(22)
            },
        ),
    ]);
    let deadlines = Deadlines {
        owner: &owner("a"),
        dates: &dates,
    };
    for (day, expected) in [
        (19, Resolution::Partial),
        (20, Resolution::Known),
        (30, Resolution::Partial),
    ] {
        let answer = run(deadlines.resolve(&view, 7, Moment(day), None)).unwrap();
        assert_eq!(answer.resolution(), expected);
    }
    let mut reminder = PendingReminder::new(9, 4, 7);
    let check = |binding, _, _| Some((ReadId(1), binding));
    for (day, due) in [(19, None), (20, Some(Moment(18)))] {
        assert_eq!(
            run(reminder.release(&view, &deadlines, Moment(day), &impact(), check)).unwrap(),
            due,
        );
    }
    dates.get_mut(&2).unwrap().due = Moment(18);
    let deadlines = Deadlines {
        owner: &owner("a"),
        dates: &dates,
    };
    assert_eq!(
        run(deadlines.resolve(&view, 7, Moment(10), None))
            .unwrap()
            .known(),
        Some(Moment(18))
    );
}

#[test]
fn hidden_and_repeated_exceptions_cannot_change_scope_or_counts() {
    let mut hidden = fact(5, None, None);
    hidden.visibility = Visibility::Private;
    let mut derived = fact(6, None, None);
    derived.derived_from.push(record(5));
    let mut copy = line(7, "Deadline");
    copy.of = Some(psyche_outlets::past::Of::Copy((&line(2, "").source).into()));
    let view = load(
        vec![copy],
        vec![
            (1, fact(1, None, None)),
            (2, fact(2, None, None)),
            (3, fact(3, None, None)),
            (4, fact(2, None, None)),
            (5, hidden),
            (6, derived),
            (7, fact(7, None, None)),
        ],
    );
    decide(&view, 2, 3, Standing::Repeats, None);
    decide(&view, 3, 5, Standing::Replaces(Why::Corrected), None);
    let dates = BTreeMap::from([
        (1, date(18)),
        (2, special(21)),
        (3, special(21)),
        (4, special(21)),
        (5, special(23)),
        (6, special(21)),
        (7, special(21)),
    ]);
    let deadlines = Deadlines {
        owner: &owner("a"),
        dates: &dates,
    };
    let answer = run(deadlines.resolve(&view, 7, Moment(10), None)).unwrap();
    assert_eq!(answer.known(), Some(Moment(21)));
    assert_eq!(
        answer.origins(),
        &BTreeMap::from([(
            Moment(21),
            BTreeSet::from([line(2, "").source, line(3, "").source]),
        )])
    );
    assert_eq!(
        run(deadlines.resolve(&view, 8, Moment(10), None))
            .unwrap()
            .known(),
        Some(Moment(18))
    );
}

#[test]
fn an_invisible_exception_neither_suppresses_the_fallback_nor_exposes_validation() {
    let mut hidden = fact(2, Some(10), Some(10));
    hidden.visibility = Visibility::Private;
    let view = load(vec![], vec![(1, fact(1, None, None)), (2, hidden)]);
    let dates = BTreeMap::from([
        (1, date(18)),
        (
            2,
            Date {
                exception: Some(Exception { revision: 7, of: 2 }),
                ..date(21)
            },
        ),
    ]);
    let deadlines = Deadlines {
        owner: &owner("a"),
        dates: &dates,
    };
    let answer = run(deadlines.resolve(&view, 7, Moment(10), None)).unwrap();
    assert_eq!(answer.known(), Some(Moment(18)));
    assert_eq!(
        answer.origins(),
        &BTreeMap::from([(Moment(18), BTreeSet::from([line(1, "").source]))])
    );
}

#[test]
fn scheduling_uses_the_same_half_open_window_as_recall() {
    let view = load(
        vec![],
        vec![(1, fact(1, None, None)), (2, fact(2, Some(10), Some(20)))],
    );
    let dates = BTreeMap::from([(1, date(18)), (2, special(21))]);
    let deadlines = Deadlines {
        owner: &owner("a"),
        dates: &dates,
    };
    for (day, due) in [(9, 18), (10, 21), (19, 21), (20, 18)] {
        let mut pending = PendingReminder::new(9, 4, 7);
        let check = |binding, date, mark| {
            assert_eq!(date, Moment(due));
            assert_eq!(mark, run(view.mark(deadlines.owner)).unwrap());
            Some((ReadId(1), binding))
        };
        let released =
            run(pending.release(&view, &deadlines, Moment(day), &impact(), check)).unwrap();
        assert_eq!(released, Some(Moment(due)));
    }
}

fn impact() -> ontology::Impact {
    let uses = || {
        Some(Uses {
            read: ReadId(1),
            bindings: BTreeSet::from([Binding {
                consumer: Consumer::Reminder(9),
                id: 4,
            }]),
        })
    };
    ontology::impact(
        Postgres {
            read: ReadId(1),
            projection: Projection {
                scope: 1,
                generation: 1,
                checkpoint: 1,
            },
            prior: uses(),
            current: uses(),
            new_matches: uses(),
        },
        Graph::Offline,
        |_| Some(ReadId(1)),
    )
    .unwrap()
}

#[test]
fn pending_reminder_reads_again_after_withdrawal_or_correction() {
    for withdraw in [true, false] {
        let mut pending = PendingReminder::new(9, 4, 7);
        let dates = BTreeMap::from([(1, date(18)), (2, special(21)), (3, special(22))]);
        let deadlines = Deadlines {
            owner: &owner("a"),
            dates: &dates,
        };
        let view = MemoryView::default();
        let impact = impact();
        let check = |b, due, _| {
            assert_eq!(due, Moment(21));
            Some((ReadId(1), b))
        };
        let attempt = |pending: &mut PendingReminder| {
            run(pending.release(&view, &deadlines, Moment(10), &impact, check)).unwrap()
        };
        let empty = run(deadlines.resolve(&view, 7, Moment(10), None)).unwrap();
        assert_eq!(empty.resolution(), Resolution::Unknown);
        assert_eq!(attempt(&mut pending), None);
        let claims = (1..=3).map(|n| (n, fact(n, None, None), vec![])).collect();
        run(view.apply(
            deadlines.owner,
            &Batch {
                claims,
                upto: Mark {
                    record: 3,
                    withdrawal: 0,
                },
                ..Batch::default()
            },
        ))
        .unwrap();
        let answer = run(deadlines.resolve(&view, 7, Moment(10), None)).unwrap();
        assert_eq!(answer.resolution(), Resolution::Contested);
        assert_eq!(answer.origins().len(), 2);
        assert_eq!(attempt(&mut pending), None);
        if withdraw {
            run(view.apply(
                deadlines.owner,
                &Batch {
                    fallen: vec![record(3)],
                    upto: Mark {
                        record: 3,
                        withdrawal: 1,
                    },
                    ..Batch::default()
                },
            ))
            .unwrap();
        } else {
            decide(&view, 3, 2, Standing::Replaces(Why::Corrected), None);
        }
        assert_eq!(
            run(pending.release(&view, &deadlines, Moment(10), &impact, |_, _, _| None)).unwrap(),
            None
        );
        let stale = |b, _, _| Some((ReadId(2), b));
        assert_eq!(
            run(pending.release(&view, &deadlines, Moment(10), &impact, stale)).unwrap(),
            None
        );
        assert_eq!(attempt(&mut pending), Some(Moment(21)));
        assert_eq!(attempt(&mut pending), None);
    }
}
