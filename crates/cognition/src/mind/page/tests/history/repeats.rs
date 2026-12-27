// SPDX-License-Identifier: MIT
use super::*;

const FULL: &str = "The garage code is 7718.";
const REFERENCE: &str = "The garage code is the same as before.";

fn reports(later: &str) -> Material {
    let mut m = scene(&["Moved in.", FULL, later, "Repaired the door."]);
    for s in &mut m.said {
        s.session = s.source.id.clone();
    }
    m.fresh[2].repeats.push(2);
    m
}

fn check_reports(m: &Material) {
    let p = Page.settled(m, NOW).claims.remove(0);
    for (i, source) in m.said.iter().enumerate() {
        let line = p.text.lines().nth(i).unwrap();
        assert!(line.contains(&source.text), "{}", p.text);
        assert_eq!(trace(&p, i, m).unwrap().lines, [source]);
    }
}

#[test]
fn reference_committed_first_still_follows_the_value() {
    let mut m = reports(REFERENCE);
    m.fresh[1].seq = 3;
    m.fresh[2].seq = 2;
    m.fresh[2].repeats = vec![3];
    m.fresh.swap(1, 2);
    check_reports(&m);
}

#[test]
fn later_reference_survives_a_repeat_verdict() {
    let mut m = reports(REFERENCE);
    m.fresh[2].repeats.clear();
    m.verdicts.push((
        5,
        Verdict {
            earlier: record(2),
            later: record(3),
            standing: Standing::Repeats,
            boundary: None,
            learned_at: NOW,
        },
    ));
    check_reports(&m);
}

#[test]
fn shorter_retelling_keeps_both_sources() {
    check_reports(&reports("Code 7718."));
}

#[test]
fn added_detail_survives_a_repeat_link() {
    check_reports(&reports("The garage code is 7718 for Mira."));
}

#[test]
fn only_whitespace_changes_fold_across_a_different_retelling() {
    let mut m = reports(REFERENCE);
    m.fresh[3].repeats.push(3);
    m.fresh[3].claim.text = " The garage  code is 7718. ".into();
    let p = Page.settled(&m, NOW).claims.remove(0);
    assert_eq!(p.derived_from, [record(1), record(2), record(3)]);
    assert_eq!(p.text.matches("7718").count(), 1);
}

#[test]
fn withdrawing_the_value_leaves_the_reference_and_other_steps() {
    let mut m = reports(REFERENCE);
    let old = Page.settled(&m, NOW).claims.remove(0);
    assert!(old.text.contains("7718") && old.text.contains(REFERENCE));
    m.said.remove(1);
    m.fresh.remove(1);
    assert!(trace(&old, 1, &m).is_none());
    check_reports(&m);
    let p = Page.settled(&m, NOW).claims.remove(0);
    assert!(!p.text.contains("7718"));
    assert_eq!(p.derived_from, [record(1), record(3), record(4)]);
}

#[test]
fn overflow_names_the_gap_and_traces_every_omitted_source() {
    let mut m = scene(&["a", "b", "c", "d", "e", "Mira", "7718", "h"]);
    for k in &mut m.fresh[1..] {
        k.repeats.push(1);
    }
    let p = Page.settled(&m, NOW).claims.remove(0);
    let lines: Vec<_> = p.text.lines().collect();
    assert_eq!(lines.len(), 7);
    assert!(lines[5].contains("2 additional reports"));
    assert_eq!(trace(&p, 5, &m).unwrap().lines, [&m.said[5], &m.said[6]]);
    assert_eq!(trace(&p, 6, &m).unwrap().lines, [&m.said[7]]);
}

#[test]
fn distinct_reports_do_not_multiply_an_event_total() {
    let mut m = relations(&["3 km", "3 km", "5 km"], Kind::Event);
    m.fresh[1].claim.text = "3 km by the river".into();
    m.fresh[1].repeats.push(1);
    let p = Page.settled(&m, NOW).claims.remove(0);
    assert!(p.text.contains("total 8 km") && p.text.contains("by the river"));
    assert_eq!(p.text.matches("5 km").count(), 1);
}

#[test]
fn a_new_repeat_link_preserves_different_steps_on_revision() {
    let page = revise_with_repeat(talks());
    assert_eq!(page.derived_from, (1..=5).map(record).collect::<Vec<_>>());
    assert_eq!(page.replaces.unwrap().claim, record(8));
    assert!(page.text.contains("planned") && page.text.contains("opened"));
}
