// SPDX-License-Identifier: MIT
use super::*;

#[test]
fn repeated_details_resolve_on_the_same_side_inside_each_batch() {
    let m = Material {
        fresh: (1..=10).map(|n| claim(n, &n.to_string(), 1)).collect(),
        ..Material::default()
    };
    let questions = Period.ask(&m, NOW);
    assert_eq!(questions.len(), 2);
    for q in questions {
        let pairs: Vec<Value> = serde_json::from_str(&q.input).unwrap();
        for side in ["old", "fresh"] {
            let mut full = BTreeMap::new();
            for pair in &pairs {
                let row = &pair[side];
                if let Some(id) = row["details_from"].as_u64() {
                    assert_eq!(full.get(&id), Some(&&row["text"]));
                } else {
                    assert_eq!(row["holder"], "Nia");
                    full.insert(pair["id"].as_u64().unwrap(), &row["text"]);
                }
            }
            assert!(full.len() < pairs.len());
        }
    }
}

#[test]
fn empty_offer_requires_confirmation_for_the_exact_batch() {
    let mut m = material();
    m.fresh[0].seq = 10;
    m.near.push(claim(5, "Rome", 1));
    let q = Period.ask(&m, NOW).remove(0);
    let read = |body: Value| Period.read(&m, &q, &Json(body.to_string()), NOW);
    for bad in [
        json!([[], 1, "compatible"]),
        json!({"answers":[]}),
        json!({"through":1,"others":"compatible"}),
        json!({"answers":[],"through":0,"others":"compatible"}),
        json!({"answers":[],"through":1,"others":true}),
        json!({"answers":[null],"through":1,"others":"compatible"}),
        json!({"answers":[{"id":0,"decision":"changed"}],"through":1,"others":"compatible"}),
        json!({"answers":[{"id":9,"decision":"ended","correction":""}],"through":1,"others":"compatible"}),
    ] {
        assert!(read(bad).is_err());
    }
    let confirmed = json!({"answers":[],"through":1,"others":"compatible"});
    assert_eq!(read(confirmed).unwrap(), Offer::default());
    let receipts = [q.key];
    // Reconstructing the same turn yields the committed key, even though
    // there are no verdicts. A change of either endpoint needs a new key.
    let pending = |input: &Material| {
        Period
            .ask(input, Moment(999))
            .into_iter()
            .filter(|q| !receipts.contains(&q.key))
            .count()
    };
    assert_eq!(pending(&m), 0);
    m.near[1].claim.evidence[0].line.revision += 1;
    assert_eq!(pending(&m), 1);
}

#[test]
fn a_broken_exception_invalidates_the_default_but_not_valid_siblings() {
    let mut m = material();
    m.fresh[0].seq = 10;
    m.near.push(claim(5, "Rome", 1));
    let good = json!({"id":0,"decision":"changed","correction":""});
    let sparse = answer(&m, json!([good]));
    assert_eq!(sparse.verdicts.len(), 1);
    assert!(sparse.left_out.is_empty());
    for bad in [Value::Null, json!({"id":1,"decision":"unknown"})] {
        let partial = answer(&m, json!([good, bad]));
        assert_eq!(partial.verdicts, sparse.verdicts);
        assert_eq!(partial.left_out.len(), 1);
        assert!(partial.left_out[0].1.ends_with("record:5"));
    }
}

#[test]
fn standing_verdict_skips_the_pair_until_withdrawn() {
    let mut m = material();
    let v = Verdict {
        earlier: record(1),
        later: record(2),
        standing: Standing::Together,
        boundary: None,
        learned_at: NOW,
    };
    m.verdicts.push((3, v));
    assert!(Period.ask(&m, NOW).is_empty());
    assert!(Period.settled(&m, NOW).verdicts.is_empty());
    m.verdicts.clear();
    assert_eq!(Period.ask(&m, NOW).len(), 1);
}

#[test]
fn simulated_pairs_have_a_separate_request_and_cannot_answer_real_pairs() {
    let mut m = material();
    let mut a = claim(3, "Lyon", 1);
    let mut b = claim(4, "Tokyo", 2);
    a.claim.fiction = true;
    b.claim.fiction = true;
    m.near.push(a);
    m.fresh.push(b);
    let questions = Period.ask(&m, NOW);
    assert_eq!(questions.len(), 2);
    let answer = Json(r#"{"answers":[{"id":1,"decision":"changed","correction":""}],"through":1,"others":"compatible"}"#.into());
    assert!(Period.read(&m, &questions[0], &answer, NOW).is_err());
    let offer = Period.read(&m, &questions[1], &answer, NOW).unwrap();
    assert!(offer.claims.is_empty());
    assert_eq!(offer.verdicts[0].earlier, record(3));
    assert_eq!(offer.verdicts[0].later, record(4));
    let input: Value = serde_json::from_str(&questions[1].input).unwrap();
    assert_eq!(input[0]["fresh"]["fiction"], true);
}

#[test]
fn next_move_targets_the_fresh_record_once_and_leaves_closed_history_alone() {
    let mut m = material();
    m.near[0].replaced_by = Some(2);
    m.near.append(&mut m.fresh);
    m.fresh.push(claim(12, "Bern", 11));
    let o = answer(&m, json!([{"id":0,"decision":"changed"}]));
    assert!(o.left_out.is_empty());
    assert_eq!(o.verdicts.len(), 1);
    assert_eq!(o.verdicts[0].earlier, record(2));
}

#[test]
fn two_successors_need_an_explicit_dispute_and_withdrawal_reopens_the_prior_span() {
    let mut m = material();
    let kyoto = verdict(&m, "changed");
    let first = m.fresh.remove(0);
    m.fresh.push(claim(3, "New York", 6));
    let york = verdict(&m, "changed");
    let rows = [m.near.remove(0), first, m.fresh[0].clone()];
    let mut links = vec![kyoto, york];
    assert!(
        history(&rows, &links, None)
            .iter()
            .all(|k| k.undecided.is_empty())
    );
    m.near.push(rows[1].clone());
    links.push(verdict(&m, "undecided"));
    let both = history(&rows, &links, None);
    assert_eq!(both[1].undecided, [3]);
    assert_eq!(both[2].undecided, [2]);
    assert_eq!(history(&rows[..1], &links, None)[0].claim.held.to, None);
}

#[test]
fn unlike_objects_do_not_imply_a_conflict_and_repeated_verdicts_are_idempotent() {
    let mut m = material();
    m.fresh[0] = claim(3, "New York", 6);
    let rows = [m.near[0].clone(), m.fresh[0].clone()];
    let together = answer(&m, json!([]));
    assert_eq!(together, Offer::default());
    assert_eq!(history(&rows, &together.verdicts, None), rows);
    let repeat = verdict(&m, "repeat");
    assert_eq!(
        history(&rows, &[repeat.clone(), repeat], None)[0].repeats,
        [3]
    );
}

#[test]
fn unresolvable_answers_do_not_grant_replacement_authority() {
    let o = answer(&material(), json!([{"id":0,"decision":"unrelated"}]));
    assert!(o.claims.is_empty() && o.verdicts.is_empty());
    assert_eq!(o.left_out[0].0, Item::Claim(2));
    assert!(o.left_out[0].1.starts_with("unrelated"));
    let mut m = material();
    m.near[0].claim.holder = "Other".into();
    m.fresh[0].claim.text = "The original entry was a mistake. Nia never lived there.".into();
    assert_eq!(verdict(&m, "corrected").standing, Standing::Undecided);
    for (quote, expected) in [
        ("made up", Standing::Undecided),
        ("was a mistake", Standing::Replaces(Why::Corrected)),
    ] {
        let o = answer(
            &m,
            json!([{"id":0,"decision":"corrected","correction":quote}]),
        );
        assert_eq!(o.verdicts[0].standing, expected);
        assert_eq!(o.verdicts[0].boundary, None);
    }
}

#[test]
fn only_earlier_standing_records_are_addressable_even_when_inputs_overlap() {
    let mut m = material();
    let mut replaced = claim(2, "Rome", 1);
    replaced.replaced_by = Some(4);
    m.fresh[0].seq = 4;
    m.near
        .extend([replaced, m.fresh[0].clone(), claim(5, "Danang", 10)]);
    let o = answer(&m, json!([{"id":0,"decision":"changed"}]));
    assert!(o.left_out.is_empty());
    assert_eq!(o.verdicts[0].earlier, record(1));
}

#[test]
fn reports_can_agree_or_disagree_but_never_replace_direct_knowledge() {
    for later in [true, false] {
        let mut m = material();
        let reported = if later {
            &mut m.fresh[0]
        } else {
            &mut m.near[0]
        };
        reported.claim.kind = Kind::Hearsay;
        reported.claim.origin = Some("Roo".into());
        for label in ["changed", "ended", "corrected", "undecided"] {
            assert_eq!(verdict(&m, label).standing, Standing::Undecided);
        }
        assert_eq!(verdict(&m, "repeat").standing, Standing::Repeats);
    }
}

#[test]
fn shared_content_alone_can_link_an_event_to_a_fact_across_holders() {
    let mut m = material();
    let c = &mut m.fresh[0].claim;
    c.about.clear();
    c.relation = None;
    c.holder = "Else".into();
    c.kind = Kind::Event;
    c.text = "OSLO residency ended.".into();
    // They meet, but another speaker's report leaves both standing.
    assert_eq!(verdict(&m, "ended").standing, Standing::Undecided);
    m.fresh[0].claim.holder = "Nia".into();
    let end = verdict(&m, "ended");
    assert_eq!(end.standing, Standing::Replaces(Why::Ended));
    let rows = [m.near.remove(0), m.fresh.remove(0)];
    let closed = history(&rows, &[end], None);
    assert_eq!(closed.len(), 1);
    assert_eq!(closed[0].claim.held.to, Some(Moment(6)));
}

#[test]
fn a_shared_part_of_a_name_can_link_two_opinions_of_one_holder() {
    let mut m = material();
    for (k, name, text) in [
        (&mut m.near[0], "青空", "好き"),
        (&mut m.fresh[0], "青空劇場", "嫌いになった"),
    ] {
        k.claim.kind = Kind::Opinion;
        k.claim.text = text.into();
        k.claim.about = vec![name.into()];
        k.claim.relation = None;
    }
    assert_eq!(
        verdict(&m, "changed").standing,
        Standing::Replaces(Why::Changed)
    );
}
