// SPDX-License-Identifier: AGPL-3.0-only
use super::*;

#[test]
fn a_separate_mention_blocks_an_alias_with_a_wordless_reason() {
    let mut m = material(vec![fact(1, "Nia is also called Nine.", &["Nia", "Nine"])]);
    let t = Concept::default();
    assert_eq!(t.ask(&m, NOW).len(), 1);
    m.near
        .push(fact(2, "Nia and Nine arrived.", &["Nia", "Nine"]));
    assert!(t.ask(&m, NOW).is_empty());
    assert_eq!(
        t.settled(&m, NOW).left_out,
        [(Item::Claim(1), "insufficient_evidence".into())]
    );
}

#[test]
fn local_category_time_follows_the_record_supplying_the_bound() {
    let mut m = material(vec![link(1, ["Pip", "instance_of", "birds"])]);
    m.fresh[0].claim.utc_offset_min = Some(-210);
    let mut parent = link(2, ["birds", "kind_of", "animals"]);
    parent.claim.holder.clear();
    parent.claim.utc_offset_min = Some(345);
    parent.claim.held.from = Some(Moment(10));
    m.near.push(parent);
    let offset = |m: &Material| Concept::default().settled(m, NOW).claims[0].utc_offset_min;
    assert_eq!(offset(&m), Some(345));
    m.fresh[0].claim.held.from = Some(Moment(12));
    assert_eq!(offset(&m), Some(-210));
    m.fresh[0].claim.held.from = None;
    m.near[0].claim.held.from = None;
    m.near[0].claim.held.to = Some(Moment(15));
    assert_eq!(offset(&m), Some(345));
}

#[test]
fn category_uses_the_first_overlapping_record_in_sequence_order() {
    let mut source = link(1, ["Pip", "instance_of", "birds"]);
    source.claim.held.from = Some(Moment(10));
    let mut m = material(vec![source]);
    for (seq, end) in [(2, 10), (4, 40), (3, 30)] {
        let mut parent = link(seq, ["birds", "kind_of", "animals"]);
        parent.claim.holder.clear();
        parent.claim.held.to = Some(Moment(end));
        m.near.push(parent);
    }
    let t = Concept::default();
    for _ in 0..2 {
        let offer = t.settled(&m, NOW);
        assert_eq!(offer.claims.len(), 1);
        assert_eq!(offer.claims[0].derived_from, [record(1), record(3)]);
        assert_eq!(offer.claims[0].held.from, Some(Moment(10)));
        assert_eq!(offer.claims[0].held.to, Some(Moment(30)));
        m.near.reverse();
    }
    m.near.truncate(1);
    assert!(t.settled(&m, NOW).claims.is_empty());
}

#[test]
fn only_the_described_name_can_gain_a_private_category() {
    let t = Concept::new(["instruments"]);
    let mut oboe = link(1, ["Aro", "played by", "Pia"]);
    oboe.claim.about.reverse();
    let mut cello = link(2, ["speaker", "plays", "the cello Brin"]);
    cello.claim.about[1] = "Brin".into();
    let harp = fact(3, "I tuned Lio, my harp.", &["speaker", "Lio"]);
    let m = material(vec![oboe, cello, harp]);
    let questions = t.ask(&m, NOW);
    assert_eq!(questions.len(), 1);
    let input: Value = serde_json::from_str(&questions[0].input).unwrap();
    assert_eq!(input["cases"].as_array().unwrap().len(), 3);
    let items: Vec<_> = m
        .fresh
        .iter()
        .enumerate()
        .map(|(i, row)| {
            let mut item = decision(i, "kind_of", &row.claim.text);
            item["category"] = json!("instruments");
            item
        })
        .collect();
    let output = t
        .read(&m, &questions[0], &answer(json!(items)), NOW)
        .unwrap();
    let links: Vec<_> = output
        .claims
        .iter()
        .map(|claim| {
            let rel = claim.relation.as_ref().unwrap();
            (rel.subject.as_str(), claim.derived_from.clone())
        })
        .collect();
    assert_eq!(
        links,
        [
            ("Aro", vec![record(1)]),
            ("Brin", vec![record(2)]),
            ("Lio", vec![record(3)])
        ]
    );
}

#[test]
fn ambiguous_or_unsupported_subjects_leave_only_record_ids_and_codes() {
    let t = Concept::new(["animals"]);
    let mut m = material(vec![
        fact(1, "Names: Kit, Pip.", &["Kit", "Pip"]),
        link(2, ["animals", "followed", "Dee"]),
        fact(3, "The speaker waited.", &["speaker", "Nora"]),
    ]);
    m.near.push(fact(4, "Names: Gem, Flo.", &["Gem", "Flo"]));
    assert!(t.ask(&m, NOW).is_empty());
    let expected: Vec<_> = (1..=3)
        .map(|n| (Item::Claim(n), "insufficient_evidence".into()))
        .collect();
    assert_eq!(t.settled(&m, NOW).left_out, expected);
}

#[test]
fn a_stated_alias_is_settled_without_a_model_and_a_doubtful_one_is_asked_about() {
    let t = Concept::default();
    let stated = material(vec![
        fact(1, "Mina is also known as Mimi.", &["Mimi", "Mina"]),
        link(2, ["Jonas", "also known as", "Jo"]),
        link(3, ["Nell", "is-alias-of", "Eleanor"]),
    ]);
    assert!(t.ask(&stated, NOW).is_empty());
    let names = |offer: Offer| -> Vec<_> {
        let edges = offer.claims.into_iter().filter_map(|c| c.relation);
        edges
            .map(|r| (r.subject, r.predicate, r.object))
            .collect::<Vec<_>>()
    };
    let same = |a: &str, b: &str| (a.to_owned(), "same_as".to_owned(), b.to_owned());
    assert_eq!(
        names(t.settled(&stated, NOW)),
        [
            same("Mina", "Mimi"),
            same("Jonas", "Jo"),
            same("Nell", "Eleanor")
        ]
    );
    // A negation or a longer sentence says something else.
    for text in [
        "Mina is not also known as Mimi.",
        "Ada says Mina is also known as Mimi.",
        "Mina is also called Mimi.",
    ] {
        let m = material(vec![fact(1, text, &["Mina", "Mimi"])]);
        assert!(names(t.settled(&m, NOW)).is_empty(), "{text}");
    }
    let doubtful = material(vec![fact(
        1,
        "Mina is also called Mimi.",
        &["Mina", "Mimi"],
    )]);
    assert_eq!(t.ask(&doubtful, NOW).len(), 1);
}
