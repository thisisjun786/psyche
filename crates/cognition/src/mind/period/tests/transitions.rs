// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::mind::{
    ports::{Batch, Mark, Scope, View},
    recall::{MemoryView, trace},
};
use psyche_outlets::{Owner, seat_test::block};

fn link(a: &Kept, b: &Kept, why: Why) -> Verdict {
    Verdict {
        earlier: record(a.seq),
        later: record(b.seq),
        standing: Standing::Replaces(why),
        boundary: if why == Why::Changed {
            b.claim.held.from
        } else {
            None
        },
        learned_at: b.claim.learned_at,
    }
}

fn spans(rows: &[Kept], links: &[Verdict], known: Option<i64>) -> Vec<(u64, Option<i64>)> {
    history(rows, links, known)
        .into_iter()
        .map(|k| (k.seq, k.claim.held.to.map(|t| t.0)))
        .collect()
}

#[test]
fn a_stored_change_in_report_order_cannot_close_the_later_home() {
    let mut rows = [claim(1, "Kyoto", 6), claim(2, "Oslo", 1)];
    rows[1].claim.learned_at = Moment(10);
    let mut change = link(&rows[0], &rows[1], Why::Changed);
    change.learned_at = Moment(12);
    let links = [change];
    assert_eq!(spans(&rows, &links, Some(9)), [(1, None)]);
    assert_eq!(spans(&rows, &links, Some(11)), [(2, None), (1, None)]);
    assert_eq!(spans(&rows, &links, Some(12)), [(2, Some(6)), (1, None)]);
}

#[test]
fn the_next_move_compares_against_the_current_home_even_after_a_backfill() {
    let mut current = claim(1, "Kyoto", 6);
    let mut past = claim(2, "Oslo", 1);
    past.claim.learned_at = Moment(10);
    current.replaced_by = Some(2);
    let change = link(&current, &past, Why::Changed);
    let m = Material {
        near: vec![current, past],
        fresh: vec![claim(4, "Rome", 15)],
        verdicts: vec![(3, change)],
        ..Material::default()
    };
    let v = verdict(&m, "changed");
    assert_eq!((v.earlier, v.later), (record(1), record(4)));
}

#[test]
fn correcting_a_move_does_not_reopen_the_previous_home() {
    let rows = [
        claim(1, "Rome", 1),
        claim(2, "Paris", 4),
        claim(3, "Cork", 7),
    ];
    let mut change = link(&rows[0], &rows[1], Why::Changed);
    change.learned_at = Moment(5);
    let correction = link(&rows[1], &rows[2], Why::Corrected);
    let mut links = [correction, change];
    assert_eq!(spans(&rows, &links, Some(3)), [(1, None)]);
    assert_eq!(spans(&rows, &links, Some(4)), [(1, None), (2, None)]);
    assert_eq!(spans(&rows, &links, Some(5)), [(1, Some(4)), (2, None)]);
    assert_eq!(spans(&rows, &links, Some(7)), [(1, Some(4)), (3, None)]);
    links.reverse();
    assert_eq!(spans(&rows, &links, None), [(1, Some(4)), (3, None)]);
}

#[test]
fn each_known_correction_removes_its_own_target() {
    let rows = [
        claim(1, "Rome", 1),
        claim(2, "Paris", 4),
        claim(3, "Cork", 7),
    ];
    let links = [
        link(&rows[0], &rows[1], Why::Corrected),
        link(&rows[1], &rows[2], Why::Corrected),
    ];
    assert_eq!(spans(&rows, &links, Some(6)), [(2, None)]);
    assert_eq!(spans(&rows, &links, None), [(3, None)]);
}

#[test]
fn correction_before_change_and_withdrawn_middle_have_distinct_histories() {
    let [a, b, c] = [
        claim(1, "Rome", 1),
        claim(2, "Paris", 4),
        claim(3, "Cork", 7),
    ];
    let links = [link(&a, &b, Why::Corrected), link(&b, &c, Why::Changed)];
    assert_eq!(
        spans(&[a.clone(), b, c.clone()], &links, None),
        [(2, Some(7)), (3, None)]
    );
    assert_eq!(spans(&[a, c], &links, None), [(1, None), (3, None)]);
}

#[test]
fn an_explicit_same_day_change_leaves_an_empty_first_interval() {
    let rows = [claim(1, "Rome", 4), claim(2, "Paris", 4)];
    let links = [link(&rows[0], &rows[1], Why::Changed)];
    assert_eq!(spans(&rows, &links, None), [(1, Some(4)), (2, None)]);
}

fn redrawn() -> Material {
    let mut predecessor = claim(9, "Rome", 2);
    predecessor.claim.said_at = Some(Moment(3));
    predecessor.claim.learned_at = Moment(15);
    Material {
        fresh: vec![predecessor],
        near: vec![claim(4, "Cork", 6)],
        ..Default::default()
    }
}

#[test]
fn explicit_change_from_a_redrawn_predecessor_closes_its_span() {
    let m = redrawn();
    let v = link(&m.fresh[0], &m.near[0], Why::Changed);
    assert_eq!(
        spans(&[m.near[0].clone(), m.fresh[0].clone()], &[v], None),
        [(9, Some(6)), (4, None)]
    );
}

#[test]
fn an_earlier_neighbour_can_have_a_higher_number_than_the_fresh_successor() {
    let mut m = redrawn();
    std::mem::swap(&mut m.near, &mut m.fresh);
    for row in m.near.iter_mut().chain(&mut m.fresh) {
        row.claim.said_at = None;
    }
    let v = verdict(&m, "changed");
    assert_eq!((v.earlier, v.later), (record(9), record(4)));
    assert_eq!(v.boundary, Some(Moment(6)));
}

#[test]
fn rejudging_a_redrawn_predecessor_keeps_the_successor_current() {
    let m = redrawn();
    let v = verdict(&m, "changed");
    assert_eq!((v.earlier.clone(), v.later.clone()), (record(9), record(4)));
    assert_eq!(v.standing, Standing::Replaces(Why::Changed));
    let owner = Owner::new("app", "Nia", "agent").unwrap();
    let view = MemoryView::default();
    let batch = Batch {
        claims: m
            .near
            .iter()
            .chain(&m.fresh)
            .map(|k| (k.seq, k.claim.clone(), vec![]))
            .collect(),
        verdicts: vec![(10, v)],
        upto: Mark {
            record: 10,
            withdrawal: 0,
        },
        ..Default::default()
    };
    block(view.apply(&owner, &batch)).unwrap();
    let trace = block(trace(&view, &owner, 4)).unwrap();
    assert_eq!(
        trace.versions.iter().map(|k| k.seq).collect::<Vec<_>>(),
        [9, 4]
    );
    let hits = block(view.by_words(&owner, "lives", Scope::default(), 10)).unwrap();
    assert_eq!(
        hits.into_iter().map(|h| h.item).collect::<Vec<_>>(),
        [Item::Claim(4)]
    );
}
