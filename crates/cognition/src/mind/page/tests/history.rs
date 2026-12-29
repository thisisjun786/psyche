// SPDX-License-Identifier: AGPL-3.0-only
use super::*;

mod dates;
mod repeats;

#[test]
fn undated_alternatives_keep_their_sources_without_a_latest_or_earlier_label() {
    for pair in [["Oslo", "Kyoto"], ["Kyoto", "Oslo"]] {
        for reported in [false, true] {
            for kind in [Kind::Fact, Kind::Event] {
                let mut m = scene(&pair);
                m.said[1].session = "other".into();
                for k in &mut m.fresh {
                    k.claim.kind = kind;
                    k.claim.held = Span::default();
                    k.claim.said_at = reported.then_some(k.claim.learned_at);
                }
                let page = Page.settled(&m, NOW).claims.remove(0);
                for (i, text) in pair.iter().enumerate() {
                    let line = page.text.lines().nth(i).unwrap();
                    assert!(line.starts_with("Unknown order — "), "{line}");
                    assert!(line.contains(text));
                    assert_eq!(trace(&page, i, &m).unwrap().lines, [&m.said[i]]);
                }
                assert_eq!(page.text.lines().count(), 2);
            }
        }
    }
}

#[test]
fn a_historical_report_cannot_displace_the_current_home_or_appear_before_it_is_known() {
    for reported in [false, true] {
        let mut m = scene(&["Kyoto", "Oslo"]);
        m.said[1].session = "other".into();
        for (k, day) in m.fresh.iter_mut().zip([6, 1]) {
            k.claim.held.from = Some(Moment(day * 86_400_000));
            k.claim.said_at = reported.then_some(k.claim.learned_at);
        }
        // The view still carries a change recorded in report order.
        m.fresh[0].replaced_by = Some(2);
        m.verdicts.push((
            3,
            Verdict {
                earlier: record(1),
                later: record(2),
                standing: Standing::Replaces(Why::Changed),
                boundary: m.fresh[1].claim.held.from,
                learned_at: NOW,
            },
        ));
        assert!(
            Page.settled(&m, m.fresh[0].claim.learned_at)
                .claims
                .is_empty()
        );
        let before = Page.settled(&m, Moment(NOW.0 - 1)).claims.remove(0);
        assert!(!before.text.contains("Until"));
        assert!(
            before
                .text
                .lines()
                .any(|line| line.starts_with("Now — ") && line.contains("Kyoto"))
        );
        let page = Page.settled(&m, NOW).claims.remove(0);
        let mut lines = page.text.lines();
        let past = lines.next().unwrap();
        assert!(
            past.starts_with("Until 1970-01-07 — ") && past.contains("Oslo"),
            "{past}"
        );
        let current = lines.next().unwrap();
        assert!(
            current.starts_with("Now — ") && current.contains("Kyoto"),
            "{current}"
        );
        assert_eq!(trace(&page, 0, &m).unwrap().lines, [&m.said[0], &m.said[1]]);
        assert_eq!(trace(&page, 1, &m).unwrap().lines, [&m.said[0]]);
    }
}

#[test]
fn a_replacement_hint_cannot_reveal_a_not_yet_known_successor() {
    let mut m = scene(&["moved", "Oslo", "Kyoto"]);
    m.said[1].session = "other".into();
    m.fresh[1].replaced_by = Some(3);
    let page = Page
        .settled(&m, m.fresh[1].claim.learned_at)
        .claims
        .remove(0);
    assert_eq!(page.derived_from, [record(1), record(2)]);
    let last = page.text.lines().last().unwrap();
    assert!(
        last.starts_with("Now — ") && last.contains("Oslo"),
        "{last}"
    );
}

#[test]
fn an_undated_change_in_the_view_cannot_pick_a_latest_but_a_correction_can() {
    let mut m = scene(&["Oslo", "Kyoto"]);
    m.said[1].session = "other".into();
    for k in &mut m.fresh {
        k.claim.held = Span::default();
    }
    m.fresh[0].replaced_by = Some(2);
    m.verdicts.push((
        3,
        Verdict {
            earlier: record(1),
            later: record(2),
            standing: Standing::Replaces(Why::Changed),
            boundary: None,
            learned_at: NOW,
        },
    ));
    let page = Page.settled(&m, NOW).claims.remove(0);
    assert!(
        page.text
            .lines()
            .all(|line| line.starts_with("Undecided — "))
    );
    assert_eq!(trace(&page, 1, &m).unwrap().lines, [&m.said[0], &m.said[1]]);
    m.verdicts[0].1.standing = Standing::Replaces(Why::Corrected);
    let page = Page.settled(&m, NOW).claims.remove(0);
    assert!(page.text.starts_with("Corrected — "));
    assert!(
        page.text
            .lines()
            .last()
            .unwrap()
            .starts_with("Latest fact — ")
    );
}

#[test]
fn reports_of_one_launch_keep_the_launch_and_each_report_time() {
    let mut m = scene(&["The buoy launched.", "The buoy drifted at launch."]);
    m.said[1].session = "logbook".into();
    for k in &mut m.fresh {
        k.claim.kind = Kind::Event;
        k.claim.held.from = Some(Moment(86_400_000));
    }
    let radio = Moment(86_400_000 + 3_600_000);
    m.said[0].at = radio;
    m.fresh[0].claim.said_at = Some(radio);
    m.fresh[0].claim.learned_at = radio;

    let p = Page.settled(&m, NOW).claims.remove(0);
    for (i, time) in ["01:00", "1970-01-03"].iter().enumerate() {
        let line = p.text.lines().nth(i).unwrap();
        assert!(
            line.contains("1970-01-02") && line.contains(&format!("said {time}")),
            "{line}"
        );
        assert_eq!(trace(&p, i, &m).unwrap().lines, [&m.said[i]]);
    }
}

fn talks() -> Material {
    let mut m = scene(&["opened", "planned", "approved", "built", "in service"]);
    for (i, s) in m.said.iter_mut().enumerate() {
        s.session = format!("talk{i}");
    }
    for (k, day) in m.fresh.iter_mut().zip([4, 1, 2, 3, 5]) {
        k.claim.held.from = Some(Moment(day * 86_400_000));
    }
    m
}

#[test]
fn present_is_marked_once_among_all_dated_steps_in_event_order() {
    let m = talks();
    assert!(Page.ask(&m, NOW).is_empty());
    let p = Page.settled(&m, NOW).claims.remove(0);
    let lines: Vec<_> = p.text.lines().collect();
    assert_eq!(lines.len(), 5);
    assert!(lines[4].starts_with("Now — "));
    assert!(lines[4].contains("in service"));
    assert_eq!(p.text.matches("in service").count(), 1);
    for (i, seq) in [2, 3, 4, 1, 5].into_iter().enumerate() {
        assert!(lines[i].starts_with(if i == 4 { "Now — " } else { "Earlier — " }));
        assert!(lines[i].contains(&format!("1970-01-0{}", i + 2)));
        let step = trace(&p, i, &m).unwrap();
        assert_eq!(step.claims, [&m.fresh[seq - 1]]);
        assert_eq!(step.lines, [&m.said[seq - 1]]);
    }
}

#[test]
fn a_single_extraction_cannot_create_a_history() {
    let mut m = scene(&["one", "two", "three"]);
    for row in &mut m.fresh {
        row.claim.learned_at = NOW;
    }
    assert!(Page.ask(&m, NOW).is_empty());
    assert!(Page.settled(&m, NOW).claims.is_empty());
}

#[test]
fn citation_positions_survive_restoring_physical_record_numbers() {
    let mut m = talks();
    let mut p = Page.settled(&m, NOW).claims.remove(0);
    m.fresh[1].seq = 37;
    p.derived_from[1] = record(37);
    assert_eq!(trace(&p, 0, &m).unwrap().lines, [&m.said[1]]);
}

#[test]
fn an_update_only_rebuilds_the_touched_subject_from_complete_support() {
    let mut m = talks();
    let mut last = m.fresh.pop().unwrap();
    for k in &mut m.fresh {
        k.claim.about.push("river".into())
    }
    let previous = Page.settled(&m, NOW).claims;
    assert_eq!(previous.len(), 2);
    m.near = std::mem::take(&mut m.fresh);
    for (seq, claim) in (10..).zip(previous) {
        m.near.push(Kept {
            seq,
            claim,
            replaced_by: None,
            undecided: vec![],
            repeats: vec![],
        });
    }
    last.seq = 12;
    m.fresh.push(last);
    let pages = Page.settled(&m, NOW).claims;
    assert_eq!(pages.len(), 1);
    assert!(Page.ask(&m, NOW).is_empty());
    assert_eq!(pages[0].about, ["ξ"]);
    assert_eq!(pages[0].derived_from.len(), 5);
    assert!(pages[0].replaces.is_some());
    m.near.remove(0);
    assert!(Page.settled(&m, NOW).claims.is_empty());
}

#[test]
fn an_unresolved_pair_is_shown_together_with_both_sources() {
    let mut m = talks();
    m.verdicts.push((
        8,
        Verdict {
            earlier: record(4),
            later: record(5),
            standing: Standing::Undecided,
            boundary: None,
            learned_at: NOW,
        },
    ));
    let p = Page.settled(&m, NOW).claims.remove(0);
    let i = p
        .text
        .lines()
        .position(|s| s.contains("Undecided"))
        .unwrap();
    assert_eq!(trace(&p, i, &m).unwrap().lines, [&m.said[3], &m.said[4]]);
    for source in &m.said[3..] {
        assert_eq!(p.text.matches(&source.text).count(), 1);
        let line = p.text.lines().find(|s| s.contains(&source.text)).unwrap();
        assert!(line.starts_with("Undecided — "));
    }
    assert_eq!(p.text.lines().count(), 5);
    assert!(p.derived_from.contains(&record(8)));
}

#[test]
fn matching_subjects_are_whole_names_and_only_latest_versions_are_found() {
    let m = talks();
    let mut page = Page.settled(&m, NOW).claims.remove(0);
    page.about = vec!["Blue Lake".into()];
    let latest = Kept {
        seq: 10,
        claim: page,
        replaced_by: None,
        undecided: vec![],
        repeats: vec![],
    };
    let old = Kept {
        seq: 9,
        replaced_by: Some(10),
        ..latest.clone()
    };
    let pages = [old, latest];
    assert_eq!(find("How has blue lake changed?", &pages), [&pages[1]]);
    assert!(find("blue lakes", &pages).is_empty());
}

#[test]
fn overlapping_events_follow_report_order_but_disjoint_events_follow_dates() {
    let mut m = talks();
    m.fresh[1].claim.held.to = Some(Moment(6 * 86_400_000));
    let page = Page.settled(&m, NOW).claims.remove(0);
    let sequence: Vec<_> = (0..5)
        .map(|i| trace(&page, i, &m).unwrap().claims[0].seq)
        .collect();
    assert_eq!(sequence, [2, 3, 4, 1, 5]);
    m.fresh[1].claim.said_at = Some(NOW);
    let page = Page.settled(&m, NOW).claims.remove(0);
    assert_eq!(trace(&page, 4, &m).unwrap().claims[0].seq, 2);
}

#[test]
fn long_word_variants_are_candidates_not_identity_merges() {
    let m = talks();
    let mut page = Page.settled(&m, NOW).claims.remove(0);
    page.about = vec!["workshop".into()];
    let one = Kept {
        seq: 8,
        claim: page,
        replaced_by: None,
        undecided: vec![],
        repeats: vec![],
    };
    let mut two = one.clone();
    two.seq = 9;
    two.claim.about = vec!["workshops".into()];
    let pages = [one, two];
    assert_eq!(find("Our workshops", &pages), [&pages[1], &pages[0]]);
    assert!(find("work", &pages).is_empty());
}

fn revise_with_repeat(mut m: Material) -> Claim {
    let last = m.fresh.pop().unwrap();
    let previous = Page.settled(&m, NOW).claims.remove(0);
    m.near = std::mem::take(&mut m.fresh);
    m.near[1].repeats.push(1);
    m.near.push(Kept {
        seq: 8,
        claim: previous,
        replaced_by: None,
        undecided: vec![],
        repeats: vec![],
    });
    m.fresh.push(last);
    Page.settled(&m, NOW).claims.remove(0)
}

#[test]
fn new_repeat_verdict_does_not_block_the_next_talk() {
    let mut m = talks();
    m.fresh[1].claim.text = "opened".into();
    m.said[1].text = "opened".into();
    m.fresh[1].claim.evidence[0].end = 6;
    let page = revise_with_repeat(m);
    assert_eq!(
        page.derived_from,
        [record(1), record(3), record(4), record(5)]
    );
    assert_eq!(page.replaces.unwrap().claim, record(8));
}

#[test]
fn bounded_reading_keeps_original_indices_and_both_ends() {
    let m = talks();
    let p = Page.settled(&m, NOW).claims.remove(0);
    let budget = [0, 2, 4]
        .map(|n| p.text.lines().nth(n).unwrap().chars().count())
        .iter()
        .sum::<usize>()
        + 2;
    let read = excerpt(&p, budget);
    assert_eq!(read.iter().map(|(i, _)| *i).collect::<Vec<_>>(), [0, 2, 4]);
    assert_eq!(trace(&p, read[2].0, &m).unwrap().lines, [&m.said[4]]);
    assert!(excerpt(&p, 1).is_empty());
    assert_eq!(excerpt(&p, usize::MAX).len(), 5);
}

#[test]
fn undated_identical_reports_do_not_establish_separate_quantities() {
    let mut m = relations(&["20 L", "20 L", "5 L"], Kind::Event);
    for (i, k) in m.fresh.iter_mut().enumerate() {
        k.claim.held.from = None;
        m.said[i].session = format!("talk{i}");
    }
    let p = Page.settled(&m, NOW).claims.remove(0);
    assert!(p.text.contains("3 event reports"));
    assert!(!p.text.contains("total"));
    assert_eq!(p.derived_from, [record(1), record(2), record(3)]);
}
