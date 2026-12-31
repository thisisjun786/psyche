// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::mind::{
    authority::Role::{self, Future, Past, Present},
    hypothesis::{Hypothesis, Method},
    ports::Scope,
};
use psys_outlets::commit::RecordReader;

fn submit(f: &Fixture, role: Role, key: &str, rows: Vec<Proposal>) -> Committed {
    let who = owner();
    let writer = role.writer(f.seat.as_ref(), &who);
    let step = Step {
        engine: NAME.into(),
        owner: who.clone(),
        key: StepKey(key.into()),
        basis: rows.iter().flat_map(|p| p.made_from.clone()).collect(),
        seen: Some(f.receipts().last().unwrap().0),
    };
    match block(writer.claim(step, At(10), 100, 3)).unwrap() {
        Claimed::Yours(lease) => block(writer.commit(lease, rows)).unwrap(),
        Claimed::No(why) => Committed::Refused(why),
        other => panic!("{other:?}"),
    }
}

fn method() -> Proposal {
    Method::Suggest {
        text: "Offer a shorter route".into(),
        sources: vec![1],
        hypothesis: Some(Hypothesis {
            reason: "Ada may avoid interchanges".into(),
            ttl_ms: 10,
        }),
    }
    .proposal(At(10))
}

#[test]
fn one_ledger_enforces_the_host_role_on_the_whole_batch() {
    let rejected = Committed::Refused(Refusal::NotAllowed);
    for role in [Past, Present, Future] {
        let f = setup(Kind::Fact);
        let fact = block(f.seat.read(NAME, &owner(), 0, 1))
            .unwrap()
            .remove(0)
            .proposal;
        let original = Proposal {
            kind: "journal_line".into(),
            ..fact.clone()
        };
        let key = if role == Future {
            "method/1/forged"
        } else {
            "form/1/forged"
        };
        let legal = if role == Future {
            method()
        } else {
            fact.clone()
        };
        assert_eq!(submit(&f, role, key, vec![legal, original]), rejected);
        assert_eq!(f.receipts().len(), 1);
        let fact_result = submit(&f, role, "form/1/fact", vec![fact.clone()]);
        let method_result = submit(&f, role, "method/1/route", vec![method()]);
        match role {
            Past => {
                assert_eq!(fact_result, Committed::Written(vec![2]));
                assert_eq!(method_result, rejected);
            }
            Future => {
                assert_eq!(fact_result, rejected);
                assert_eq!(method_result, Committed::Written(vec![2]));
                assert_eq!(
                    submit(
                        &f,
                        role,
                        "method/1/fake",
                        vec![Proposal {
                            kind: "mind_method".into(),
                            ..fact
                        }]
                    ),
                    rejected
                );
            }
            Present => {
                assert_eq!(fact_result, rejected);
                assert_eq!(method_result, rejected);
                assert_eq!(submit(&f, role, "turn/2/empty", vec![]), rejected);
            }
        }
    }
}

#[test]
fn hypotheses_never_become_facts_and_only_actual_use_extends_the_deadline() {
    let f = setup(Kind::Fact);
    assert_eq!(
        submit(&f, Future, "method/1/route", vec![method()]),
        Committed::Written(vec![2])
    );
    let (engine, view) = f.follow();
    let suggestions = |now| block(engine.suggestions(&owner(), At(now))).unwrap();
    assert_eq!(suggestions(19)[0].text, "Offer a shorter route");
    assert!(suggestions(20).is_empty());
    assert!(
        block(view.by_words(&owner(), "interchanges", Scope::default(), 10))
            .unwrap()
            .is_empty()
    );
    assert_eq!(f.list().claims.len(), 1);
    assert_eq!(
        submit(
            &f,
            Future,
            "method/1/used",
            vec![Method::Used { method: 2 }.proposal(At(18))]
        ),
        Committed::Written(vec![3])
    );
    assert_eq!(suggestions(27)[0].last_used, Some(At(18)));
    assert!(suggestions(28).is_empty());
    assert_eq!(
        submit(
            &f,
            Future,
            "method/1/refuted",
            vec![Method::Refuted { method: 2 }.proposal(At(19))]
        ),
        Committed::Written(vec![4])
    );
    assert!(suggestions(21).is_empty());
    assert!(
        block(f.follow().0.suggestions(&owner(), At(21)))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_direct_correction_invalidates_advice_based_on_the_old_fact() {
    let f = setup(Kind::Fact);
    assert_eq!(
        submit(&f, Future, "method/1/route", vec![method()]),
        Committed::Written(vec![2])
    );
    let (engine, _) = f.follow();
    assert_eq!(
        block(engine.suggestions(&owner(), At(11))).unwrap().len(),
        1
    );
    assert_eq!(
        block(f.edits.correct(&owner(), &f.journal, f.journal.edit(1, 2))),
        Ok(3)
    );
    assert!(
        block(engine.suggestions(&owner(), At(31)))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_valid_step_name_does_not_authorize_wrong_or_malformed_records() {
    let f = setup(Kind::Fact);
    let memory = reading(&f);
    let rejected = Committed::Refused(Refusal::NotAllowed);
    assert_eq!(submit(&f, Past, "think/1/method", vec![method()]), rejected);
    assert_eq!(
        submit(
            &f,
            Future,
            "method/1/memory",
            vec![method(), memory.clone()]
        ),
        rejected
    );
    for (role, key, tag) in [
        (Past, "think/1/link", kind::LINK),
        (Future, "method/1/forged", kind::METHOD),
    ] {
        let forged = Proposal {
            kind: tag.into(),
            body: Json("{}".into()),
            ..memory.clone()
        };
        assert_eq!(submit(&f, role, key, vec![forged]), rejected);
    }
    assert_eq!(
        submit(&f, Past, "think/1/reading", vec![memory]),
        Committed::Written(vec![2])
    );
}

#[test]
fn a_correction_suspends_advice_derived_through_a_reading() {
    let f = setup(Kind::Fact);
    assert_eq!(
        submit(&f, Past, "think/1/reading", vec![reading(&f)]),
        Committed::Written(vec![2])
    );
    let advice = Method::Suggest {
        text: "Offer local transit".into(),
        sources: vec![2],
        hypothesis: Some(Hypothesis {
            reason: "Ada may want directions".into(),
            ttl_ms: 100,
        }),
    };
    assert_eq!(
        submit(
            &f,
            Future,
            "method/1/transit",
            vec![advice.proposal(At(10))]
        ),
        Committed::Written(vec![3])
    );
    let (engine, _) = f.follow();
    assert_eq!(
        block(engine.suggestions(&owner(), At(11))).unwrap().len(),
        1
    );
    assert_eq!(
        block(f.edits.correct(&owner(), &f.journal, f.journal.edit(1, 3))),
        Ok(4)
    );
    assert!(
        block(engine.suggestions(&owner(), At(31)))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn advice_cannot_hide_a_guess_behind_an_unbounded_method() {
    let f = setup(Kind::Fact);
    assert_eq!(
        submit(&f, Past, "think/1/reading", vec![reading(&f)]),
        Committed::Written(vec![2])
    );
    let advice = Method::Suggest {
        text: "Offer local transit".into(),
        sources: vec![2],
        hypothesis: None,
    };
    assert_eq!(
        submit(
            &f,
            Future,
            "method/1/transit",
            vec![advice.proposal(At(10))]
        ),
        Committed::Written(vec![3])
    );
    assert!(
        block(f.follow().0.suggestions(&owner(), At(11)))
            .unwrap()
            .is_empty()
    );
    let overflow = Method::Suggest {
        text: "Offer a walk".into(),
        sources: vec![1],
        hypothesis: Some(Hypothesis {
            reason: "Ada may prefer a quiet route".into(),
            ttl_ms: u64::MAX,
        }),
    };
    assert_eq!(
        submit(
            &f,
            Future,
            "method/1/overflow",
            vec![overflow.proposal(At(10))]
        ),
        Committed::Refused(Refusal::NotAllowed)
    );
}

#[test]
fn a_background_replacement_also_invalidates_indirect_advice() {
    let f = setup(Kind::Fact);
    write(&*f.seat, "think/1/reading", vec![reading(&f)]);
    let advice = Method::Suggest {
        text: "Offer local transit".into(),
        sources: vec![2],
        hypothesis: Some(Hypothesis {
            reason: "Ada may want directions".into(),
            ttl_ms: 100,
        }),
    };
    write(&*f.seat, "method/1/transit", vec![advice.proposal(At(10))]);
    let (engine, _) = f.follow();
    assert_eq!(
        block(engine.suggestions(&owner(), At(11))).unwrap().len(),
        1
    );
    assert!(
        opening::open_at(&engine, 16000, 11)[0]
            .text
            .contains("enjoys living in Oslo")
    );
    let mut next = f.list().claims.remove(0).claim;
    next.text = "Seoul".into();
    next.learned_at = Moment(20);
    write(
        &*f.seat,
        "form/1/second",
        vec![Proposal {
            kind: kind::CLAIM.into(),
            body: Json(serde_json::to_string(&next).unwrap()),
            made_from: next.rests_on(),
            at: At(20),
        }],
    );
    let verdict = Verdict {
        earlier: Ref::from(&record(1)),
        later: Ref::from(&record(4)),
        standing: Standing::Replaces(Why::Changed),
        boundary: Some(Moment(20)),
        learned_at: Moment(20),
    };
    write(
        &*f.seat,
        "think/1/period",
        vec![Proposal {
            kind: kind::VERDICT.into(),
            body: Json(serde_json::to_string(&verdict).unwrap()),
            made_from: verdict.rests_on(),
            at: At(20),
        }],
    );
    assert!(
        block(engine.suggestions(&owner(), At(21)))
            .unwrap()
            .is_empty()
    );
    let fresh = opening::open_at(&f.follow().0, 16000, 21);
    let mut texts = fresh.iter().map(|note| &note.text);
    assert!(texts.all(|text| !text.contains("enjoys living in Oslo")));
}

#[test]
fn a_shared_journal_edit_during_publication_blocks_stale_advice() {
    use std::{
        pin::pin,
        task::{Context, Waker},
    };
    let f = setup(Kind::Fact);
    assert_eq!(
        submit(&f, Future, "method/1/route", vec![method()]),
        Committed::Written(vec![2])
    );
    let (_, view) = f.follow();
    let mut reader = seat::Seat::open(&f.dir);
    reader.pending_first = true;
    let engine = Engine::new(
        Arc::new(reader),
        Arc::new(Journal(f.journal.0.clone())),
        view.clone(),
        "test".into(),
    );
    let who = owner();
    let mark = block(view.mark(&who)).unwrap();
    let mut advice = pin!(engine.suggestions(&who, At(11)));
    // The seat check yields after the engine has selected the suggestion.
    assert!(
        advice
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
            .is_pending()
    );
    assert!(block(view.retire(&who, mark, &[Ref::from(&source("first"))])).unwrap());
    assert_eq!(block(view.mark(&who)).unwrap(), mark);
    assert_eq!(
        block(advice).unwrap_err().0,
        "advice changed during selection"
    );
    assert!(block(engine.suggestions(&who, At(12))).unwrap().is_empty());
}
