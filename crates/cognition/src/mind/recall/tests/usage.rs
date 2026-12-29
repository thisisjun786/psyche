// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use std::collections::BTreeMap;

#[test]
fn a_stale_snapshot_cannot_report_withdrawn_hits_even_without_a_note() {
    let view = load(vec![line(1, "red")], vec![(7, claim(1, "red"))]);
    let o = owner("a");
    for id in [record(7), line(1, "").source] {
        let seat = Withdrawn(id);
        let mut query = Query::new(&o, "red", Moment(100));
        query.chars = 0;
        query.seat = Some(&seat);
        assert!(run(recall(&view, &query)).is_err());
    }
}

const DAY: i64 = 86_400_000;

fn used(n: u64) -> Usage {
    Usage {
        confirmed: n,
        last_used_at: Some(Moment(0)),
        ..Usage::default()
    }
}

#[test]
fn counts_ignore_exposure_and_decay_at_exact_elapsed_boundaries() {
    for (count, bucket) in [(0, 0), (1, 1), (2, 1), (3, 2), (9, 2), (10, 3), (100, 3)] {
        for usage in [
            used(count),
            Usage {
                exposures: u64::MAX,
                handoffs: count,
                ..used(0)
            },
        ] {
            let fresh = usage.reason(Moment(30 * DAY - 1), Moment(4), 0.25);
            assert_eq!(
                (fresh.bucket, fresh.effective_bucket, fresh.decay),
                (bucket, bucket, 0)
            );
            for elapsed in [30 * DAY, 180 * DAY - 1] {
                let old = usage.reason(Moment(elapsed), Moment(4), 0.25);
                assert_eq!(old.effective_bucket, bucket.saturating_sub(1));
                assert_eq!(old.decay, bucket - old.effective_bucket);
            }
            let expired = usage.reason(Moment(180 * DAY), Moment(4), 0.25);
            assert_eq!(
                (expired.bucket, expired.effective_bucket, expired.decay),
                (bucket, 0, bucket)
            );
        }
    }
    for confirmed in [9, u64::MAX] {
        let usage = Usage {
            handoffs: 1,
            ..used(confirmed)
        };
        assert_eq!(usage.reason(Moment(1), Moment(0), 0.).bucket, 3);
    }
}

#[test]
fn judged_ties_drive_delivery_and_explain_both_sides_of_the_cut() {
    let view = load(vec![line(1, "red bud"), line(2, "red rose")], vec![]);
    let o = owner("a");
    let mut q = Query::new(&o, "red", Moment(30 * DAY));
    q.chars = 110;
    let tie = Score(vec![0.5, 0.5]);
    q.judge = Some(&tie);
    let original = run(recall(&view, &q)).unwrap();
    assert!(original.ranking.hits.iter().all(|h| h.audit.is_none()));
    assert!(original.note.unwrap().text.contains("red bud"));

    let bud = Item::Said(line(1, "").source);
    let rose = Item::Said(line(2, "").source);
    let usage = BTreeMap::from([
        (bud.clone(), used(100)),
        (
            rose.clone(),
            Usage {
                exposures: u64::MAX,
                ..Usage::default()
            },
        ),
        (Item::Claim(999), used(100)),
    ]);
    q.usage = Some(&usage);
    let result = run(recall(&view, &q)).unwrap();
    let hits = &result.ranking.hits;
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].item, bud);
    assert_eq!(hits[1].item, rose);
    let text = result.note.unwrap().text;
    assert!(text.contains("red bud") && !text.contains("red rose"));
    let first = hits[0].audit.unwrap();
    assert_eq!(first.selection, Selection::Selected);
    assert_eq!(
        first.reason,
        RankReason {
            relevance: 0.5,
            recency: Moment(1),
            bucket: 3,
            effective_bucket: 2,
            decay: 1,
        }
    );
    let second = hits[1].audit.unwrap();
    assert_eq!(second.selection, Selection::ExcludedByBudget);
    assert_eq!(
        second.reason,
        RankReason {
            relevance: 0.5,
            recency: Moment(2),
            bucket: 0,
            effective_bucket: 0,
            decay: 0,
        }
    );

    q.now = Moment(180 * DAY);
    let expired = run(recall(&view, &q)).unwrap();
    assert_eq!(expired.ranking.hits[0].item, rose);
    assert!(expired.note.unwrap().text.contains("red rose"));

    let unequal = Score(vec![0.5, 0.5_f32.next_up()]);
    q.now = Moment(10);
    q.judge = Some(&unequal);
    assert_eq!(run(recall(&view, &q)).unwrap().ranking.hits[0].item, rose);
}

#[test]
fn fusion_ties_use_handoffs_and_a_stale_excluded_claim_blocks_the_result() {
    let view = load(vec![line(1, "red")], vec![(7, claim(2, "blue"))]);
    let o = owner("a");
    let mut q = Query::new(&o, "red", Moment(5));
    q.per_path = 1;
    q.vector = &[1., 0.];
    q.chars = 110;
    let original = run(recall(&view, &q)).unwrap();
    assert_eq!(original.ranking.hits[0].item, Item::Claim(7));
    let red = Item::Said(line(1, "").source);
    let usage = BTreeMap::from([(
        red.clone(),
        Usage {
            handoffs: 1,
            ..used(0)
        },
    )]);
    q.usage = Some(&usage);
    let result = run(recall(&view, &q)).unwrap();
    assert_eq!(result.ranking.hits[0].item, red);
    let excluded = &result.ranking.hits[1];
    assert_eq!(excluded.item, Item::Claim(7));
    let audit = excluded.audit.unwrap();
    assert_eq!(audit.selection, Selection::ExcludedByBudget);
    assert_eq!(audit.reason.relevance, Ranked::contribution(1));
    assert_eq!(audit.reason.recency, Moment(2));
    let note = result.note.unwrap();
    assert!(note.text.contains("red") && !note.text.contains("blue"));
    assert!(!note.from.contains(&SourceRef::from(&record(7))));
    for id in [record(7), line(2, "").source] {
        let seat = Withdrawn(id);
        let query = Query {
            seat: Some(&seat),
            cancel: q.cancel.clone(),
            ..q
        };
        assert!(run(recall(&view, &query)).is_err());
    }
}

#[test]
fn a_cited_line_is_not_a_selected_original_when_only_the_claim_is_shown() {
    let mut statement = claim(1, "I spotted red roses");
    statement.text = "Mira spotted red roses".into();
    let source = line(1, "I spotted red roses");
    let view = load(vec![source.clone()], vec![(7, statement)]);
    let o = owner("a");
    let mut q = Query::new(&o, "red", Moment(5));
    let usage = BTreeMap::new();
    q.usage = Some(&usage);
    let result = run(recall(&view, &q)).unwrap();
    let note = result.note.unwrap();
    assert!(note.from.contains(&SourceRef::from(&source.source)));
    assert!(note.text.contains("Mira spotted") && !note.text.contains("I spotted"));
    assert!(result.delivered.is_empty());
    let hits = &result.ranking.hits;
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].audit.unwrap().selection, Selection::Selected);
    assert_eq!(hits[1].audit.unwrap().selection, Selection::Suppressed);
}

#[test]
fn historical_recall_omits_future_counts_and_out_of_scope_items() {
    let view = load(vec![line(1, "red"), line(9, "red")], vec![]);
    let o = owner("a");
    let mut q = Query::new(&o, "red", Moment(10));
    q.scope.known_by = Some(Moment(5));
    let newer = Usage {
        last_used_at: Some(Moment(8)),
        ..used(100)
    };
    let usage = BTreeMap::from([
        (Item::Said(line(1, "").source), newer),
        (Item::Said(line(9, "").source), newer),
    ]);
    q.usage = Some(&usage);
    let hits = run(recall(&view, &q)).unwrap().ranking.hits;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].item, Item::Said(line(1, "").source));
    assert_eq!(hits[0].audit.unwrap().reason.bucket, 0);
}
