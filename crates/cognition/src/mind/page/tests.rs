// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::mind::{
    claim::{Quote, Relation},
    ports::Said,
};
use serde_json::json;

const NOW: Moment = Moment(864_000_000);
const PAGE: Page = Page;

#[test]
fn both_page_forms_cite_every_branch() {
    let mut m = scene(&["old", "moved", "corrected"]);
    m.fresh[0].replaced_by = Some(2);
    for (id, why) in [(2, Why::Changed), (3, Why::Corrected)] {
        m.verdicts.push((
            id + 2,
            Verdict {
                earlier: record(1),
                later: record(id),
                standing: Standing::Replaces(why),
                boundary: Some(NOW),
                learned_at: NOW,
            },
        ));
    }
    let d = drafts(&m, NOW).remove(0);
    let lines = d.account(NOW).0;
    assert_eq!(lines.iter().filter(|l| l.ids.contains(&1)).count(), 2);
    assert_eq!(d.timeline(NOW)[0].ids, BTreeSet::from([1, 2, 3]));
}
fn scene(texts: &[&str]) -> Material {
    let mut m = Material {
        holder: "agent".into(),
        ..Material::default()
    };
    for (seq, text) in (1u64..).zip(texts) {
        let line = Ref {
            id: format!("msg{seq}"),
            revision: 3,
        };
        let at = Moment(i64::try_from(seq).unwrap() * 86_400_000);
        m.said.push(Said {
            of: None,
            utc_offset_min: None,
            source: line.clone(),
            session: "s".into(),
            place: seq,
            speaker: "ξ".into(),
            person: false,
            other: false,
            at,
            text: text.to_string(),
        });
        let claim = Claim {
            confidence: None,
            other: false,
            visibility: Default::default(),
            layer: Default::default(),
            revision_state: None,
            kind: Kind::Fact,
            holder: "ξ".into(),
            origin: None,
            text: text.to_string(),
            relation: None,
            about: vec!["ξ".into()],
            held: Span {
                from: Some(at),
                to: None,
            },
            said_at: Some(at),
            utc_offset_min: None,
            held_utc_offset_min: None,
            learned_at: at,
            fiction: false,
            evidence: vec![Quote {
                line,
                start: 0,
                end: text.len().try_into().unwrap(),
            }],
            derived_from: vec![],
            replaces: None,
        };
        m.fresh.push(Kept {
            seq,
            claim,
            replaced_by: None,
            undecided: vec![],
            repeats: vec![],
        });
    }
    m
}

#[test]
fn an_account_dates_the_report_and_its_interval_on_their_own_calendars() {
    let mut m = scene(&["Orchard"]);
    let claim = &mut m.fresh[0].claim;
    claim.held.from = Some(Moment(1_709_078_400_000));
    // 00:30 on 2024-03-01 at UTC+9, still the day before in UTC.
    claim.said_at = Some(Moment(1_709_220_600_000));
    claim.utc_offset_min = Some(540);
    claim.held_utc_offset_min = Some(0);
    let text = account::dated(&m.fresh[0]);
    assert!(
        text.starts_with("since 2024-02-28, said 2024-03-01 00:30"),
        "{text}"
    );
}

fn relations(objects: &[&str], kind: Kind) -> Material {
    let mut m = scene(objects);
    for k in &mut m.fresh {
        k.claim.kind = kind;
        k.claim.relation = Some(Relation {
            subject: "ξ".into(),
            predicate: "collected".into(),
            object: k.claim.text.clone(),
        });
    }
    m
}

#[test]
fn no_single_claim_answers_the_total_but_the_page_does() {
    let m = relations(&["2.5 kg", "3 kg", "1 kg"], Kind::Event);
    assert!(m.fresh.iter().all(|k| !k.claim.text.contains("6.5 kg")));
    assert!(PAGE.ask(&m, NOW).is_empty());
    let p = PAGE.settled(&m, NOW).claims.remove(0);
    assert!(p.text.contains("3 recorded events") && p.text.contains("total 6.5 kg"));
    assert_eq!(
        p.rests_on().iter().map(Ref::from).collect::<Vec<_>>(),
        [record(1), record(2), record(3)]
    );
    assert_eq!(p.learned_at, NOW);
    assert_eq!(
        trace(&p, 0, &m).unwrap().lines,
        m.said.iter().collect::<Vec<_>>()
    );
}

#[test]
fn repeats_need_distinct_sources_and_a_majority() {
    let mut m = relations(&["train", "bus", "train"], Kind::Event);
    assert!(
        PAGE.settled(&m, NOW).claims[0]
            .text
            .contains("usual train (2/3)")
    );
    m.fresh[2].claim.evidence = m.fresh[0].claim.evidence.clone();
    assert!(PAGE.settled(&m, NOW).claims.is_empty());
    let q = PAGE.ask(&m, NOW).remove(0);
    let a = Json(json!({"groups":[{"mode":"preference","ids":[1,3]}]}).to_string());
    assert!(PAGE.read(&m, &q, &a, NOW).unwrap().claims.is_empty());
}

#[test]
fn output_is_scoped_to_fresh_subject_and_world() {
    let mut m = relations(&["1 kg", "2 kg", "9 kg", "8 kg", "7 kg"], Kind::Event);
    m.fresh[2].claim.fiction = true;
    m.fresh[3].claim.fiction = true;
    m.fresh[4].claim.kind = Kind::Reading;
    m.near = relations(&["old", "older"], Kind::Fact).fresh;
    for k in &mut m.near {
        k.seq += 10;
        k.claim.about = vec!["other".into()];
        k.claim.relation = None
    }
    let out = PAGE.settled(&m, NOW);
    assert_eq!(out.claims.len(), 2);
    assert!(!out.claims[0].fiction && out.claims[0].text.contains("total 3 kg"));
    assert_eq!(out.claims[0].derived_from, [record(1), record(2)]);
    assert!(out.claims[1].fiction && out.claims[1].text.starts_with("[fiction]"));
    assert_eq!(out.claims[1].derived_from, [record(3), record(4)]);
}

#[test]
fn concurrent_values_remain_undecided_until_explicitly_replaced() {
    let mut m = relations(&["red", "blue"], Kind::Fact);
    assert!(!PAGE.settled(&m, NOW).claims[0].text.contains("Undecided"));
    m.fresh[0].undecided.push(2);
    let p = PAGE.settled(&m, NOW).claims.remove(0);
    assert!(p.text.contains("Undecided") && p.text.contains("red") && p.text.contains("blue"));
    for (why, label) in [
        (Why::Changed, "Changed at 1970-01-03"),
        (Why::Ended, "Ended at 1970-01-03, no successor"),
        (Why::Corrected, "mistaken account"),
    ] {
        m.fresh[0].undecided.clear();
        let verdict = Verdict {
            earlier: record(1),
            later: record(2),
            standing: Standing::Replaces(why),
            boundary: m.fresh[1].claim.held.from,
            learned_at: NOW,
        };
        m.verdicts = vec![(3, verdict)];
        let p = PAGE.settled(&m, NOW).claims.remove(0);
        assert!(p.text.contains(label) && !p.text.contains("Undecided"));
        assert_eq!(p.derived_from, [record(1), record(2), record(3)]);
    }
}

#[test]
fn disjoint_intervals_and_future_change_do_not_close_current_state_early() {
    let mut m = relations(&["a", "b"], Kind::Fact);
    m.fresh[0].claim.held.from = Some(Moment(-1));
    m.fresh[0].claim.held.to = Some(NOW);
    m.fresh[1].claim.held.from = Some(NOW);
    let p = PAGE.settled(&m, NOW).claims.remove(0);
    assert!(
        p.text.contains("Past")
            && p.text.contains("1969-12-31")
            && p.text.contains("Current report")
    );
    let verdict = Verdict {
        earlier: record(1),
        later: record(2),
        standing: Standing::Replaces(Why::Changed),
        boundary: Some(NOW),
        learned_at: Moment(0),
    };
    m.verdicts.push((3, verdict));
    assert!(
        PAGE.settled(&m, Moment(0)).claims[0]
            .text
            .contains("Scheduled")
    );
}

mod answers;
mod history;
use answers::reply;

#[test]
fn history_is_never_fed_back_or_used_as_support() {
    let mut m = scene(&["first", "second", "third"]);
    let new = m.fresh.pop().unwrap();
    let q = PAGE.ask(&m, NOW).remove(0);
    let a = reply(json!([{"mode":"context","ids":[1,2]}]));
    let mut prior = PAGE.read(&m, &q, &a, NOW).unwrap().claims.remove(0);
    prior.text = "invented by an earlier page".into();
    m.near.push(Kept {
        seq: 8,
        claim: prior,
        repeats: vec![],
        replaced_by: None,
        undecided: vec![],
    });
    assert!(PAGE.ask(&m, NOW).is_empty());
    m.fresh.push(new);
    let q = PAGE.ask(&m, NOW).remove(0);
    assert!(!q.input.contains("invented"));
    assert!(PAGE.read(&m, &q, &a, NOW).unwrap().claims.is_empty());
    let a = reply(json!([{"mode":"sequence","ids":[1,2,3]}]));
    let page = PAGE.read(&m, &q, &a, NOW).unwrap().claims.remove(0);
    assert_eq!(
        page.replaces,
        Some(Replaces {
            claim: record(8),
            why: Why::Reread
        })
    );
    assert_eq!(page.derived_from, [record(1), record(2), record(3)]);
    assert_eq!(m.near[0].claim.text, "invented by an earlier page");
}

#[test]
fn repeats_are_transitive_and_do_not_trigger_rewrites() {
    let mut m = relations(&["3 km", "3 km", "3 km", "5 km"], Kind::Event);
    m.fresh[1].repeats.push(1);
    m.fresh[2].repeats.push(2);
    let page = PAGE.settled(&m, NOW).claims.remove(0);
    assert!(page.text.contains("total 8 km"));
    assert_eq!(page.derived_from, [record(1), record(4)]);
    m.near.push(m.fresh.remove(3));
    m.near.push(m.fresh.remove(0));
    assert!(PAGE.settled(&m, NOW).claims.is_empty());
    assert!(PAGE.ask(&m, NOW).is_empty());
}

#[test]
fn a_long_history_advances_and_older_pages_remain_traceable() {
    let mut m = relations(&["a", "b", "c", "d", "e", "f", "g"], Kind::Fact);
    let last = m.fresh.pop().unwrap();
    let old = PAGE.settled(&m, NOW).claims.remove(0);
    m.near.push(Kept {
        seq: 8,
        claim: old,
        replaced_by: None,
        undecided: vec![],
        repeats: vec![],
    });
    m.fresh.push(last);
    let page = PAGE.settled(&m, NOW).claims.remove(0);
    assert_eq!(page.text.lines().count(), 6);
    assert_eq!(trace(&page, 0, &m).unwrap().lines, [&m.said[6]]);
    assert_eq!(trace(&m.near[0].claim, 5, &m).unwrap().lines, [&m.said[0]]);
}

#[test]
fn verdict_repeat_counts_once_even_before_the_view_projects_it() {
    let mut m = relations(&["10 L", "10 L", "5 L"], Kind::Event);
    let v = Verdict {
        earlier: record(1),
        later: record(2),
        standing: Standing::Repeats,
        boundary: None,
        learned_at: NOW,
    };
    m.verdicts.push((4, v));
    let before = PAGE.settled(&m, Moment(NOW.0 - 1)).claims.remove(0);
    assert!(before.text.contains("total 25 L"));
    let p = PAGE.settled(&m, NOW).claims.remove(0);
    assert!(p.text.contains("total 15 L"));
    // The total rests on the decision that merged two of the events.
    assert_eq!(p.derived_from, [record(1), record(3), record(4)]);
}
