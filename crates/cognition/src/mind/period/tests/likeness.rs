// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::mind::claim::{Quote, Relation, Span};

const NOW: Moment = Moment(90);

fn say(seq: u64, text: &str) -> Kept {
    Kept {
        seq,
        claim: Claim {
            confidence: None,
            visibility: Default::default(),
            layer: Default::default(),
            revision_state: None,
            kind: Kind::Fact,
            holder: "Ada".into(),
            origin: None,
            text: text.into(),
            relation: None,
            about: vec!["Ada".into()],
            held: Span::default(),
            said_at: Some(Moment(seq.try_into().unwrap())),
            utc_offset_min: None,
            held_utc_offset_min: None,
            learned_at: Moment(1),
            fiction: false,
            always: false,
            evidence: vec![Quote {
                line: Ref {
                    id: format!("line-{seq}"),
                    revision: 1,
                },
                start: 0,
                end: 3,
            }],
            derived_from: vec![],
            replaces: None,
        },
        replaced_by: None,
        undecided: vec![],
        repeats: vec![],
    }
}

fn links(near: Vec<Kept>, fresh: Vec<Kept>, alike: &[(u64, u64)]) -> Vec<(String, String)> {
    let m = Material {
        near,
        fresh,
        alike: alike.to_vec(),
        ..Material::default()
    };
    assert!(Duplicate.ask(&m, NOW).is_empty());
    let offer = Duplicate.settled(&m, NOW);
    assert!(offer.claims.is_empty() && offer.left_out.is_empty());
    offer
        .verdicts
        .into_iter()
        .map(|v| {
            assert_eq!(v.standing, Standing::Repeats);
            assert_eq!(v.rests_on().len(), 2);
            (v.earlier.id, v.later.id)
        })
        .collect()
}

fn pair(a: u64, b: u64) -> (String, String) {
    (format!("record:{a}"), format!("record:{b}"))
}

#[test]
fn close_wording_links_to_the_first_report_and_plain_likeness_does_not() {
    let near = || {
        vec![
            say(1, "Ada likes green tea."),
            say(2, "Ada enjoys green tea."),
        ]
    };
    let fresh = || vec![say(3, "Ada really likes green tea.")];
    assert_eq!(links(near(), fresh(), &[(3, 1), (3, 2)]), [pair(1, 3)]);
    assert!(links(near(), fresh(), &[]).is_empty());
    // Identical words need no vector.
    assert_eq!(
        links(near(), vec![say(3, "Ada likes green tea.")], &[]),
        [pair(1, 3)]
    );
    // Within one batch, each later report links itself.
    assert_eq!(
        links(
            vec![],
            [near(), fresh()].concat(),
            &[(1, 2), (1, 3), (2, 3)]
        ),
        [pair(1, 2), pair(1, 3)]
    );
}

#[test]
fn a_visible_difference_outweighs_close_vectors() {
    let old = say(1, "Ada lives in Seoul.");
    let mut other_holder = say(2, "Ada lives in Seoul now.");
    other_holder.claim.holder = "Ben".into();
    let mut fiction = say(2, "Ada lives in Seoul now.");
    fiction.claim.fiction = true;
    let mut opinion = say(2, "Ada lives in Seoul now.");
    opinion.claim.kind = Kind::Opinion;
    let mut hearsay = say(2, "Ada lives in Seoul now.");
    hearsay.claim.kind = Kind::Hearsay;
    let mut ended = say(2, "Ada lived in Seoul.");
    ended.claim.held.to = Some(Moment(1));
    for fresh in [
        say(2, "Ada lives in Busan."),
        say(2, "Ada lives in Seoulton."),
        say(2, "Ada does not live in Seoul."),
        say(2, "Ada no longer lives in Seoul."),
        say(2, "Ada lives in 2 places in Seoul."),
        other_holder,
        fiction,
        opinion,
        hearsay,
        ended,
    ] {
        assert!(
            links(vec![old.clone()], vec![fresh.clone()], &[(2, 1)]).is_empty(),
            "{}",
            fresh.claim.text
        );
    }
    // A short name inside another word is not a mention of it.
    let mut ann = say(2, "Ada visits every week.");
    ann.claim.about.push("Ann".into());
    let annual = say(1, "Ada visits the annual fair every week.");
    assert!(links(vec![annual], vec![ann], &[(2, 1)]).is_empty());
    let mut replaced = old;
    replaced.replaced_by = Some(9);
    assert!(
        links(
            vec![replaced],
            vec![say(2, "Ada lives in Seoul.")],
            &[(2, 1)]
        )
        .is_empty()
    );
    let korean = |a, b| links(vec![say(1, a)], vec![say(2, b)], &[(2, 1)]);
    assert!(korean("준은 커피를 마신다.", "준은 커피를 마시지 않는다.").is_empty());
    assert_eq!(
        korean("준은 커피를 좋아한다.", "준은 커피를 즐긴다.").len(),
        1
    );
}

#[test]
fn separate_occurrences_are_not_one_event() {
    let event = |seq, from: Option<i64>| {
        let mut row = say(seq, "Ada ran by the river.");
        row.claim.kind = Kind::Event;
        row.claim.held.from = from.map(Moment);
        row
    };
    let link = |a, b| links(vec![event(1, a)], vec![event(2, b)], &[(2, 1)]);
    assert!(link(None, None).is_empty());
    assert!(link(Some(1), Some(2)).is_empty());
    assert_eq!(link(Some(1), Some(1)), [pair(1, 2)]);
}

fn clash(rows: &[Kept]) -> Option<(u64, u64)> {
    contested(&rows.iter().collect::<Vec<_>>(), &BTreeSet::new())
}

#[test]
fn only_one_slot_with_two_values_looks_contested() {
    let seoul = say(1, "Ada lives in Seoul.");
    let busan = say(5, "Ada lives in Busan.");
    let tea = say(3, "Ada bought a kettle at the market.");
    // Relevance order does not decide which report came first.
    let rows = [busan.clone(), tea.clone(), seoul.clone()];
    assert_eq!(clash(&rows), Some((1, 5)));
    assert_eq!(clash(&[seoul.clone(), tea]), None);
    let korean = [say(1, "준은 서울에 산다."), say(2, "준은 부산에 산다.")];
    assert_eq!(clash(&korean), Some((1, 2)));
    // More detail is no conflict. A negation is.
    assert_eq!(
        clash(&[
            say(1, "Ada has a cat."),
            say(2, "Ada has a cat named Miso.")
        ]),
        None
    );
    assert_eq!(
        clash(&[say(1, "Ada has a cat."), say(2, "Ada has seen snow.")]),
        None,
        "one shared word is too little"
    );
    assert_eq!(
        clash(&[say(1, "Ada has a cat."), say(2, "Ada no longer has a cat.")]),
        Some((1, 2))
    );
    // Another speaker, the same moment, or an existing verdict.
    let mut ben = busan.clone();
    ben.claim.holder = "Ben".into();
    assert_eq!(clash(&[seoul.clone(), ben]), None);
    let mut once = busan.clone();
    once.claim.said_at = seoul.claim.said_at;
    assert_eq!(clash(&[seoul.clone(), once]), None);
    let rows = [&seoul, &busan];
    for judged in [(record(1), record(5)), (record(5), record(1))] {
        assert_eq!(contested(&rows, &[judged].into()), None);
    }
}

#[test]
fn a_shared_relation_outranks_shared_words() {
    let related = |seq, text: &str, object: &str| {
        let mut row = say(seq, text);
        row.claim.relation = Some(Relation {
            subject: "Ada".into(),
            predicate: "home".into(),
            object: object.into(),
        });
        row
    };
    let rows = [
        say(1, "Ada parks the old car by the north gate."),
        say(2, "Ada parks the new car by the north gate."),
        related(3, "Ada lives in Seoul.", "Seoul"),
        related(4, "Ada moved to Busan.", "Busan"),
    ];
    assert_eq!(clash(&rows), Some((3, 4)));
}

#[test]
fn an_opposite_relation_is_a_conflict_and_not_a_repeat() {
    let feels = |seq, predicate: &str| {
        let mut row = say(seq, &format!("Ada {predicate} tea."));
        row.claim.relation = Some(Relation {
            subject: "Ada".into(),
            predicate: predicate.into(),
            object: "tea".into(),
        });
        row
    };
    let link = |a, b| links(vec![a], vec![b], &[(2, 1)]);
    let (likes, hates) = (feels(1, "likes"), feels(2, "hates"));
    assert!(link(likes.clone(), hates.clone()).is_empty());
    assert_eq!(clash(&[likes.clone(), hates]), Some((1, 2)));
    // No list of opposites is complete. The predicate alone keeps them apart.
    assert!(link(likes.clone(), feels(2, "rejects")).is_empty());
    assert_eq!(link(likes, say(2, "Ada likes tea a lot.")), [pair(1, 2)]);
    // Without a relation the words must show it.
    assert!(link(say(1, "Ada likes tea."), say(2, "Ada hates tea.")).is_empty());
    let korean = link(say(1, "준은 차를 좋아한다."), say(2, "준은 차를 싫어한다."));
    assert!(korean.is_empty());
}

#[test]
fn numbers_and_names_keep_their_order() {
    let link = |a: &str, b: &str| {
        let named = |seq, text| {
            let mut row = say(seq, text);
            row.claim.about = vec!["Ann".into(), "Ben".into()];
            row
        };
        links(vec![named(1, a)], vec![named(2, b)], &[(2, 1)]).len()
    };
    for (a, b) in [
        ("The budget is 1.5 million.", "The budget is 5.1 million."),
        ("The budget is 1.5 million.", "The budget is 15 million."),
        ("It opens from 3 to 5.", "It opens from 5 to 3."),
        ("Ann paid Ben.", "Ben paid Ann."),
    ] {
        assert_eq!(link(a, b), 0, "{a} {b}");
    }
    let same = ("The budget is 1.5 million.", "Its budget is (1.5) million");
    assert_eq!(link(same.0, same.1), 1);
    assert_eq!(link("Ann paid Ben.", "Ann has paid Ben."), 1);
    // A name can be implied by the text and listed only beside it.
    assert_eq!(link("Ann paid Ben.", "She paid Ben."), 1);
}
