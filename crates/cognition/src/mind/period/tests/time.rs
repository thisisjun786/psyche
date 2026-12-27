// SPDX-License-Identifier: MIT
use super::*;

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
