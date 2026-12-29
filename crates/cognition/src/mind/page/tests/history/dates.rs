// SPDX-License-Identifier: AGPL-3.0-only
use super::*;

const DAY: i64 = 86_400_000;

fn report(kind: Kind, from: i64, to: Option<i64>) -> String {
    let mut m = scene(&["The ferry changed docks."]);
    let k = &mut m.fresh[0];
    k.claim.kind = kind;
    k.claim.held = Span {
        from: Some(Moment(from * DAY)),
        to: to.map(|d| Moment(d * DAY)),
    };
    k.claim.said_at = Some(Moment(400 * DAY));
    account::dated(k)
}

#[test]
fn local_history_uses_the_successors_day_for_the_boundary() {
    let mut m = scene(&["The ferry used dock A.", "The ferry moved to dock B."]);
    m.said[1].session = "later".into();
    m.fresh[0].claim.utc_offset_min = Some(-210);
    m.fresh[1].claim.utc_offset_min = Some(540);
    m.fresh[0].replaced_by = Some(2);
    m.verdicts.push((
        3,
        Verdict {
            earlier: record(1),
            later: record(2),
            standing: Standing::Replaces(Why::Changed),
            boundary: Some(Moment(2 * DAY - 32_400_000)),
            learned_at: NOW,
        },
    ));
    let p = Page.settled(&m, NOW).claims.remove(0);
    assert!(p.text.starts_with("Until 1970-01-03 — "), "{}", p.text);
    assert!(p.text.contains("since 1970-01-01"));
}

#[test]
fn one_day_event_does_not_imply_an_end_to_its_result() {
    assert_eq!(
        report(Kind::Event, 4, Some(5)),
        "1970-01-05, said 1971-02-05 (ξ) The ferry changed docks."
    );
}

#[test]
fn event_includes_only_days_it_touched() {
    assert!(report(Kind::Event, -2, Some(1)).starts_with("1969-12-30 through 1970-01-01,"));
}

#[test]
fn whole_calendar_month_keeps_month_precision() {
    assert!(report(Kind::Event, 31, Some(59)).starts_with("1970-02, said "));
}

#[test]
fn whole_calendar_year_keeps_year_precision() {
    assert!(report(Kind::Event, 0, Some(365)).starts_with("1970, said "));
}

#[test]
fn fact_retains_its_exclusive_end() {
    assert!(report(Kind::Fact, 4, Some(5)).starts_with("since 1970-01-05 until 1970-01-06,"));
}

#[test]
fn open_fact_has_no_invented_end() {
    assert!(report(Kind::Fact, 4, None).starts_with("since 1970-01-05, said "));
}

#[test]
fn a_single_event_has_one_traceable_latest_history_line() {
    let mut m = scene(&["The ferry moved."]);
    m.fresh[0].claim.kind = Kind::Event;
    // Exercise the renderer without changing the two-source publication rule.
    let draft = Draft {
        subject: "ferry",
        fiction: false,
        holder: &m.holder,
        previous: None,
        rows: vec![&m.fresh[0]],
        fresh: BTreeSet::from([1]),
        repeats: Default::default(),
        verdicts: vec![],
        decisions: vec![],
        history: true,
    };
    let lines = draft.timeline(NOW);
    assert_eq!(lines.len(), 1);
    assert!(lines[0].text.starts_with("Latest — 1970-01-02 "));
    assert_eq!(lines[0].ids, BTreeSet::from([1]));
    assert!(Page.settled(&m, NOW).claims.is_empty());
}

#[test]
fn a_changed_value_and_its_successor_appear_once_in_order() {
    let mut m = scene(&["The ferry used dock A.", "The ferry moved to dock B."]);
    m.said[1].session = "later".into();
    m.fresh[0].replaced_by = Some(2);
    m.fresh[1].claim.kind = Kind::Event;
    m.fresh[1].claim.held.to = Some(Moment(3 * DAY));
    m.verdicts.push((
        3,
        Verdict {
            earlier: record(1),
            later: record(2),
            standing: Standing::Replaces(Why::Changed),
            boundary: Some(Moment(2 * DAY)),
            learned_at: NOW,
        },
    ));
    let p = Page.settled(&m, NOW).claims.remove(0);
    let lines = excerpt(&p, usize::MAX);
    assert_eq!(lines.len(), 2);
    assert!(lines[0].1.starts_with("Until 1970-01-03 — "));
    assert!(lines[1].1.starts_with("Latest — 1970-01-03 "));
    assert_eq!(excerpt(&p, lines[1].1.chars().count()), [lines[1]]);
    for (i, s) in m.said.iter().enumerate() {
        assert_eq!(p.text.matches(&s.text).count(), 1);
        assert!(lines[i].1.contains(&s.text));
    }
    assert_eq!(trace(&p, 0, &m).unwrap().lines, [&m.said[0], &m.said[1]]);
    assert_eq!(trace(&p, 1, &m).unwrap().lines, [&m.said[1]]);
    m.fresh.pop();
    m.said.pop();
    assert!(trace(&p, 0, &m).is_none() && trace(&p, 1, &m).is_none());
}

#[test]
fn a_short_excerpt_keeps_the_current_step_between_past_and_future() {
    let mut m = talks();
    m.fresh[4].claim.held.from = Some(Moment(12 * DAY));
    let p = Page.settled(&m, NOW).claims.remove(0);
    let budget = [0, 3, 4]
        .map(|n| p.text.lines().nth(n).unwrap().chars().count())
        .iter()
        .sum::<usize>()
        + 2;
    let selected = excerpt(&p, budget);
    assert_eq!(
        selected.iter().map(|(i, _)| *i).collect::<Vec<_>>(),
        [0, 3, 4]
    );
    assert!(selected[1].1.starts_with("Now — "));
    assert!(selected[2].1.starts_with("Future — "));
    assert_eq!(excerpt(&p, selected[1].1.chars().count()), [selected[1]]);
    assert_eq!(trace(&p, 3, &m).unwrap().lines, [&m.said[0]]);
}

#[test]
fn correction_is_not_a_change_of_state_and_missing_dates_are_not_guessed() {
    let mut m = scene(&["The dock is blue.", "The dock is green."]);
    m.said[1].session = "later".into();
    m.fresh[0].replaced_by = Some(2);
    for (why, label) in [(Why::Corrected, "Corrected"), (Why::Changed, "Earlier")] {
        m.verdicts = vec![(
            3,
            Verdict {
                earlier: record(1),
                later: record(2),
                standing: Standing::Replaces(why),
                boundary: None,
                learned_at: NOW,
            },
        )];
        let p = Page.settled(&m, NOW).claims.remove(0);
        let lines = excerpt(&p, usize::MAX);
        assert_eq!(lines.len(), 2);
        assert!(lines[0].1.starts_with(&format!("{label} — ")));
        assert!(lines[0].1.contains("blue") && !lines[0].1.contains("until"));
        assert!(lines[1].1.starts_with("Now — ") && lines[1].1.contains("green"));
        assert_eq!(trace(&p, 0, &m).unwrap().lines, [&m.said[0], &m.said[1]]);
    }
}

#[test]
fn fiction_keeps_its_warning_when_only_the_present_fits() {
    let mut m = talks();
    for k in &mut m.fresh {
        k.claim.fiction = true;
    }
    let p = Page.settled(&m, NOW).claims.remove(0);
    let latest = p.text.lines().last().unwrap();
    assert!(p.fiction && p.text.lines().all(|l| l.starts_with("[fiction] ")));
    assert_eq!(excerpt(&p, latest.chars().count()), [(4, latest)]);
    assert!(latest.starts_with("[fiction] Now — "));
    assert_eq!(trace(&p, 4, &m).unwrap().lines, [&m.said[4]]);
}

#[test]
fn a_report_date_alone_does_not_establish_present_validity() {
    let mut m = talks();
    m.fresh[4].claim.held = Span::default();
    let p = Page.settled(&m, NOW).claims.remove(0);
    let line = p.text.lines().last().unwrap();
    assert!(line.starts_with("Latest fact — said "));
    assert_eq!(excerpt(&p, line.chars().count()), [(4, line)]);
    assert!(!p.text.contains("Now — "));
}
