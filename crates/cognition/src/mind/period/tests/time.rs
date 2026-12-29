// SPDX-License-Identifier: AGPL-3.0-only
use super::*;

fn homes(backfill: bool, reported: bool) -> Material {
    let mut homes = [("Oslo", 1), ("Kyoto", 6)];
    if backfill {
        homes.reverse();
    }
    let report = |seq, (city, from)| {
        let mut k = claim(seq, city, from);
        k.claim.learned_at = Moment(if seq == 1 { 10 } else { 20 });
        k.claim.said_at = reported.then_some(k.claim.learned_at);
        k
    };
    Material {
        near: vec![report(1, homes[0])],
        fresh: vec![report(2, homes[1])],
        ..Material::default()
    }
}

#[test]
fn neither_arrival_nor_report_order_can_resolve_two_undated_states() {
    for backfill in [false, true] {
        for reported in [false, true] {
            let mut m = homes(backfill, reported);
            for row in m.near.iter_mut().chain(&mut m.fresh) {
                row.claim.held = Span::default();
            }
            let change = verdict(&m, "changed");
            assert_eq!(change.standing, Standing::Undecided);
            assert_eq!(change.boundary, None);
            let rows = [m.near.remove(0), m.fresh.remove(0)];
            let projected = history(&rows, &[change], None);
            assert_eq!(projected.len(), 2);
            for k in projected {
                assert_eq!(k.replaced_by, None);
                assert_eq!(k.claim.held, Span::default());
                assert_eq!(k.undecided, [3 - k.seq]);
            }
        }
    }
}

#[test]
fn a_move_clips_the_earlier_home_only_once_both_reports_and_the_change_are_known() {
    for backfill in [false, true] {
        for reported in [false, true] {
            let mut m = homes(backfill, reported);
            let change = verdict(&m, "changed");
            let (past, current) = if backfill { (2, 1) } else { (1, 2) };
            assert_eq!(change.standing, Standing::Replaces(Why::Changed));
            assert_eq!(change.earlier, record(past));
            assert_eq!(change.later, record(current));
            assert_eq!(change.boundary, Some(Moment(6)));
            let rows = [m.near.remove(0), m.fresh.remove(0)];
            let links = [change];
            assert_eq!(history(&rows, &links, Some(19)), rows[..1]);
            let before = history(&rows, &links, Some(49));
            assert_eq!(before.len(), 2);
            assert!(
                before
                    .iter()
                    .all(|k| k.replaced_by.is_none() && k.claim.held.to.is_none())
            );
            let after = history(&rows, &links, Some(NOW.0));
            assert_eq!(after.len(), 2);
            assert_eq!(after[0].seq, past);
            assert_eq!(after[0].claim.held.to, Some(Moment(6)));
            assert_eq!(after[0].replaced_by, Some(current));
            assert_eq!(after[1].seq, current);
            assert_eq!(after[1].replaced_by, None);
            assert_eq!(after[1].claim.held.to, None);
        }
    }
}

#[test]
fn an_explicit_correction_can_be_undated_or_reach_further_back() {
    for dated in [false, true] {
        for reported in [false, true] {
            let mut m = homes(true, reported);
            m.fresh[0].claim.text = "Kyoto was a mistake. Nia lived in Oslo.".into();
            if !dated {
                for row in m.near.iter_mut().chain(&mut m.fresh) {
                    row.claim.held = Span::default();
                }
            }
            let correction = verdict(&m, "corrected");
            assert_eq!(correction.standing, Standing::Replaces(Why::Corrected));
            assert_eq!(correction.boundary, None);
            let rows = [m.near.remove(0), m.fresh.remove(0)];
            assert_eq!(history(&rows, &[correction], None), rows[1..]);
        }
    }
}

#[test]
fn all_undated_successors_follow_their_predecessor() {
    let mut rows = [
        claim(1, "Oslo", 1),
        claim(2, "York", 2),
        claim(3, "Bath", 3),
    ];
    let links = [2, 3].map(|id| Verdict {
        earlier: record(1),
        later: record(id),
        standing: Standing::Replaces(Why::Changed),
        boundary: None,
        learned_at: NOW,
    });
    for k in &mut rows[1..] {
        k.claim.held.from = None;
    }
    assert_eq!(
        history(&rows, &links, None)
            .iter()
            .map(|k| k.seq)
            .collect::<Vec<_>>(),
        [1, 2, 3]
    );
}

#[test]
fn undated_rebuild_changes_a_state_and_can_itself_be_superseded() {
    let mut rows = [claim(1, "", 1), claim(2, "", 2), claim(3, "", 3)];
    for (row, (kind, text)) in rows.iter_mut().zip([
        (Kind::Fact, "The shed has a felt roof."),
        (Kind::Event, "Nia reroofed the shed with tin."),
        (Kind::Fact, "The shed now has a slate roof."),
    ]) {
        row.claim.kind = kind;
        row.claim.text = text.into();
        row.claim.held = Span::default();
        row.claim.relation = None;
        row.claim.about = vec!["shed".into()];
    }
    for adjacent in rows.windows(2) {
        let m = Material {
            near: vec![adjacent[0].clone()],
            fresh: vec![adjacent[1].clone()],
            ..Material::default()
        };
        let v = verdict(&m, "changed");
        assert_eq!(v.standing, Standing::Replaces(Why::Changed));
        assert_eq!(v.boundary, None);
        assert_eq!(v.learned_at, NOW);
        assert_eq!(
            (v.earlier, v.later),
            (record(adjacent[0].seq), record(adjacent[1].seq))
        );
    }
}

#[test]
fn undated_transition_replaces_without_borrowing_the_speech_or_judgment_time() {
    for (label, reason, text) in [
        ("changed", Why::Changed, "Nia lives in Kyoto now."),
        ("ended", Why::Ended, "Nia no longer has a home."),
    ] {
        let mut m = material();
        m.fresh[0].claim.held.from = None;
        m.fresh[0].claim.text = text.into();
        let v = verdict(&m, label);
        assert_eq!(v.standing, Standing::Replaces(reason));
        assert_eq!(v.boundary, None);
        assert_eq!(v.learned_at, NOW);
        let rows = [m.fresh.remove(0), m.near.remove(0)];
        let now = history(&rows, &[v], None);
        assert_eq!(now[0].seq, 1);
        assert_eq!(now[0].replaced_by, Some(2));
        assert_eq!(now[0].claim.held.to, None);
        assert!(now.iter().all(|k| k.undecided.is_empty()));
        if reason == Why::Changed {
            assert_eq!(now.len(), 2);
            assert_eq!(now[1].seq, 2);
            assert_eq!(now[1].claim.held.from, None);
            assert_eq!(now[1].replaced_by, None);
        } else {
            assert_eq!(now.len(), 1);
        }
    }
}

fn events() -> Material {
    let mut m = material();
    for (k, day) in [(&mut m.near[0], 1), (&mut m.fresh[0], 5)] {
        k.claim.kind = Kind::Event;
        k.claim.text = "Nia played a concert.".into();
        k.claim.said_at = Some(Moment(day * 86_400_000));
        k.claim.held = Span::default();
        k.claim.relation = None;
    }
    m
}

#[test]
fn separate_event_reports_with_the_same_words_need_judgment() {
    let mut m = events();
    for (old, new) in [(None, None), (Some(Moment(1)), Some(Moment(2)))] {
        m.near[0].claim.held.from = old;
        m.fresh[0].claim.held.from = new;
        assert!(Period.settled(&m, NOW).verdicts.is_empty());
        let input: Value = serde_json::from_str(&Period.ask(&m, NOW)[0].input).unwrap();
        assert_eq!(input[0]["old"]["said_at"], 86_400_000);
        assert_eq!(input[0]["fresh"]["said_at"], 432_000_000);
        assert_eq!(answer(&m, json!([])), Offer::default());
    }
}

#[test]
fn local_offsets_travel_with_each_side_of_a_comparison() {
    let mut m = material();
    m.near[0].claim.utc_offset_min = Some(540);
    m.fresh[0].claim.utc_offset_min = Some(-210);
    let q = Period.ask(&m, NOW).remove(0);
    let input: Value = serde_json::from_str(&q.input).unwrap();
    assert_eq!(input[0]["old"]["utc_offset_min"], 540);
    assert_eq!(input[0]["fresh"]["utc_offset_min"], -210);
    assert!(q.instructions.contains("local date"));
}

#[test]
fn one_line_can_report_two_concerts() {
    let mut m = events();
    m.fresh[0].claim.evidence[0].line = m.near[0].claim.evidence[0].line.clone();
    m.near[0].claim.held.from = Some(Moment(1));
    assert_eq!(
        Period.settled(&m, NOW).verdicts[0].standing,
        Standing::Repeats
    );
    m.fresh[0].claim.held.from = Some(Moment(2));
    assert!(Period.settled(&m, NOW).verdicts.is_empty());
    assert_eq!(answer(&m, json!([])), Offer::default());
}

#[test]
fn identical_event_reports_can_share_a_line_or_a_known_start() {
    let mut m = events();
    m.fresh[0].claim.evidence[0].line = m.near[0].claim.evidence[0].line.clone();
    m.fresh[0].claim.evidence[0].end = 4;
    assert_eq!(
        Period.settled(&m, NOW).verdicts[0].standing,
        Standing::Repeats
    );
    assert!(Period.ask(&m, NOW).is_empty());
    m.fresh[0].claim.evidence[0].line.revision += 1;
    assert_eq!(Period.ask(&m, NOW).len(), 1);
    m.near[0].claim.held.from = Some(Moment(0));
    m.fresh[0].claim.held.from = Some(Moment(0));
    assert!(Period.ask(&m, NOW).is_empty());
    assert_eq!(
        Period.settled(&m, NOW).verdicts[0].standing,
        Standing::Repeats
    );
}

/// A plan reported on day 1 for day 10, and a second report on `said` naming
/// day `day`.
fn plans(day: i64, said: i64) -> Material {
    const DAY: i64 = 86_400_000;
    let mut m = material();
    for (k, day, said) in [(&mut m.near[0], 10, 1), (&mut m.fresh[0], day, said)] {
        k.claim.kind = Kind::Event;
        k.claim.text = format!("Nia's recital is on day {day}.");
        k.claim.said_at = Some(Moment(said * DAY));
        k.claim.held = Span {
            from: Some(Moment(day * DAY)),
            to: Some(Moment((day + 1) * DAY)),
        };
    }
    m
}

#[test]
fn a_plan_moved_before_its_day_is_replaced_in_the_order_it_was_reported() {
    for day in [15, 7] {
        let m = plans(day, 5);
        let v = verdict(&m, "changed");
        assert_eq!(v.standing, Standing::Replaces(Why::Corrected), "{day}");
        assert_eq!((v.earlier, v.later), (record(1), record(2)));
        // Two recitals can both be planned. Only the answer can tell.
        assert_eq!(answer(&m, json!([])), Offer::default());
    }
}

#[test]
fn a_plan_called_off_before_its_day_is_replaced() {
    let v = verdict(&plans(7, 5), "ended");
    assert_eq!(v.standing, Standing::Replaces(Why::Corrected));
}

#[test]
fn two_states_announced_in_turn_can_both_come_to_hold() {
    let mut m = plans(15, 5);
    m.near[0].claim.kind = Kind::Fact;
    m.fresh[0].claim.kind = Kind::Fact;
    assert_eq!(Period.ask(&m, NOW).len(), 1, "a booking for one day");
    m.near[0].claim.held.to = m.fresh[0].claim.held.from;
    m.fresh[0].claim.held.to = None;
    assert!(Period.ask(&m, NOW).is_empty());
}

#[test]
fn a_day_that_has_come_is_not_a_plan_to_move() {
    for said in [10, 12] {
        assert!(Period.ask(&plans(15, said), NOW).is_empty(), "{said}");
    }
}
