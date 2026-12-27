// SPDX-License-Identifier: MIT
use super::*;
use psyche_outlets::run::Asked;
use serde_json::{Value, json};

fn redraw(words: &str) -> (Fixture, Engine, Arc<MemoryView>, u64) {
    redraw_after(words, true)
}

fn redraw_after(words: &str, withdraw: bool) -> (Fixture, Engine, Arc<MemoryView>, u64) {
    let mut f = setup(Kind::Fact);
    f.journal = Journal::new("second", words);
    let mut old = f.list().claims.remove(0).claim;
    old.text = "I live in Oslo.".into();
    let surviving = Journal::new("surviving", &old.text);
    let other = Journal::new("removed", "That is my home.");
    old.evidence = [&surviving, &other]
        .map(|journal| Quote {
            line: Ref::from(&journal.0.lines[0].source),
            start: 0,
            end: 15,
        })
        .into();
    let ids: Vec<_> = old.evidence.iter().map(|q| &q.line).collect();
    write(
        &*f.seat,
        "form/1/edit%2F%25surviving/1/0",
        vec![
            Proposal {
                kind: kind::CLAIM.into(),
                body: Json(json!(old).to_string()),
                at: At(2),
                made_from: old.rests_on(),
            },
            Proposal {
                kind: kind::LEFT_OUT.into(),
                body: Json(json!({"ids":ids, "joint":[ids]}).to_string()),
                at: At(2),
                made_from: vec![],
            },
        ],
    );
    let corrected = block(f.edits.correct(&owner(), &f.journal, f.journal.edit(2, 3))).unwrap();
    assert_eq!(f.list().claims[1].replaced_by, Some(corrected));
    if withdraw {
        f.seat.withdraw("removed");
    }
    let mut revised = surviving;
    revised.0.source.revision += 1;
    let view = Arc::new(MemoryView::default());
    let engine = Engine::new(
        f.seat.clone(),
        Arc::new(revised),
        view.clone(),
        "test".into(),
    );
    let Some(Todo::Ask(step, runs)) = block(engine.next(&owner(), At(50))).unwrap() else {
        panic!("expected redraw")
    };
    assert!(step.key.0.contains("/again/"));
    let answer = Json(json!({"claims":[{"line":1,"kind":"fact","holder":"Ada","quote":old.text,"text":old.text,"about":["Oslo"]}]}).to_string());
    let rows = engine
        .read(
            &step,
            &[Asked {
                run: &runs.first,
                answer: &answer,
            }],
        )
        .unwrap();
    assert_eq!(rows[0].kind, kind::CLAIM);
    write(&*f.seat, &step.key.0, rows);
    block(engine.follow(&owner(), &Cancel::default())).unwrap();
    (f, engine, view, corrected)
}

#[test]
fn opening_keeps_the_standing_request_while_comparison_is_offline() {
    check_standing_request(true);
}

#[test]
fn opening_ignores_the_retired_verdict_after_a_revision_without_withdrawal() {
    check_standing_request(false);
}

fn check_standing_request(withdraw: bool) {
    use psyche_outlets::outlets::{Cx, OpeningIn};
    let (f, engine, _, corrected) = redraw_after("Use metric units.", withdraw);
    let Some(Todo::Ask(step, _)) = block(engine.next(&owner(), At(60))).unwrap() else {
        panic!()
    };
    write(&*f.seat, &step.key.0, engine.give_up(&step));
    let notes = block(engine.opening(
        &OpeningIn {
            owner: owner(),
            session: "next".into(),
        },
        &Cx {
            now: At(70),
            utc_offset_min: None,
            deadline: At(3000),
            cancel: Cancel::default(),
        },
        32000,
    ))
    .unwrap();
    assert_eq!(notes.len(), 1);
    assert!(notes[0].text.contains("Use metric units."));
    assert!(!notes[0].text.contains("I live in Oslo."));
    assert!(notes[0].from.contains(&record(corrected)));
}

#[test]
fn redraw_loses_the_original_verdict_until_the_new_pair_is_judged() {
    let (f, _, view, corrected) = redraw("서울");
    let rows = block(f.edits.list(&owner(), &*view, 1)).unwrap().claims;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].seq, corrected);
    assert_eq!(rows[1].claim.text, "I live in Oslo.");
    assert!(rows.iter().all(|r| r.replaced_by.is_none()));
    assert_eq!(rows[0].undecided, [rows[1].seq]);
    assert_eq!(rows[1].undecided, [corrected]);
    assert!(
        block(view.verdicts(&owner(), &[corrected]))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn redraw_after_partial_withdrawal_keeps_only_the_correction_after_period_rejudges() {
    let (f, engine, view, corrected) = redraw("I live in Seoul, not Oslo.");
    assert_eq!(f.list().claims.last().unwrap().undecided, [corrected]);
    let engine = engine.with_thought(Arc::new(Period));
    let mut comparisons = 0;
    for _ in 0..5 {
        match block(engine.next(&owner(), At(60))).unwrap() {
            Some(Todo::Ready(step, rows)) => write(&*f.seat, &step.key.0, rows),
            Some(Todo::Ask(step, runs)) => {
                assert_eq!(runs.first.label, "moirai_period");
                let pairs: Vec<Value> = serde_json::from_str(&runs.first.input).unwrap();
                let pair = pairs
                    .iter()
                    .find(|p| {
                        p["old"]["text"] == "I live in Oslo."
                            && p["fresh"]["text"] == "I live in Seoul, not Oslo."
                    })
                    .unwrap_or_else(|| panic!("missing redrawn pair in {pairs:?}"));
                comparisons += 1;
                let answer = Json(json!({"answers":[{"id":pair["id"],"decision":"corrected","correction":"not Oslo"}],
                    "through":pairs.last().unwrap()["id"],"others":"compatible"}).to_string());
                let rows = engine
                    .read(
                        &step,
                        &[Asked {
                            run: &runs.first,
                            answer: &answer,
                        }],
                    )
                    .unwrap();
                write(&*f.seat, &step.key.0, rows);
            }
            None => break,
        }
    }
    assert_eq!(comparisons, 1);
    let listing = block(f.edits.list(&owner(), &*view, 1)).unwrap();
    let current: Vec<_> = listing
        .claims
        .iter()
        .filter(|k| k.replaced_by.is_none())
        .map(|k| k.seq)
        .collect();
    assert_eq!(current, [corrected]);
    assert!(listing.claims.iter().all(|r| r.undecided.is_empty()));
}

#[test]
fn short_correction_is_compared_even_without_reflection_and_survives_exhaustion() {
    let (f, engine, _, corrected) = redraw("서울");
    let Some(Todo::Ask(step, runs)) = block(engine.next(&owner(), At(60))).unwrap() else {
        panic!("missing comparison")
    };
    let pairs: Value = serde_json::from_str(&runs.first.input).unwrap();
    assert_eq!(pairs[0]["old"]["text"], "I live in Oslo.");
    assert_eq!(pairs[0]["fresh"]["text"], "서울");
    write(&*f.seat, &step.key.0, engine.give_up(&step));
    assert_eq!(f.list().claims.last().unwrap().undecided, [corrected]);
    f.seat.withdraw("second");
    let current = f.list().claims.pop().unwrap();
    assert_eq!(current.claim.text, "I live in Oslo.");
    assert!(current.undecided.is_empty() && current.replaced_by.is_none());
    assert!(block(engine.next(&owner(), At(70))).unwrap().is_none());
}

#[test]
fn fallen_middle_correction_redirects_the_question() {
    let (f, engine, _, corrected) = redraw("서울");
    let third = Journal::new("third", "Paris");
    let last = block(
        f.edits
            .correct(&owner(), &third, third.edit(corrected, f.list().through)),
    )
    .unwrap();
    f.seat.withdraw("second");
    assert_eq!(f.list().claims[1].undecided, [last]);
    let Some(Todo::Ask(_, runs)) = block(engine.next(&owner(), At(70))).unwrap() else {
        panic!("missing comparison")
    };
    let pairs: Value = serde_json::from_str(&runs.first.input).unwrap();
    assert_eq!(pairs[0]["fresh"]["text"], "Paris");
    assert!(!runs.first.input.contains("서울"));
}

#[test]
fn compatible_answer_in_a_normal_batch_is_not_asked_twice() {
    let (f, engine, _, _) = redraw("I live in Seoul, not Oslo.");
    let worker = engine.with_thought(Arc::new(Period));
    let Some(Todo::Ask(step, runs)) = block(worker.next(&owner(), At(60))).unwrap() else {
        panic!("missing period question")
    };
    assert!(step.key.0.starts_with("think/"));
    let pairs: Vec<Value> = serde_json::from_str(&runs.first.input).unwrap();
    let answer = Json(
        json!({"answers":[],"through":pairs.last().unwrap()["id"],"others":"compatible"})
            .to_string(),
    );
    let rows = worker
        .read(
            &step,
            &[Asked {
                run: &runs.first,
                answer: &answer,
            }],
        )
        .unwrap();
    write(&*f.seat, &step.key.0, rows);
    assert!(
        f.list()
            .claims
            .iter()
            .all(|r| r.undecided.is_empty() && r.replaced_by.is_none())
    );
    assert!(!matches!(
        block(worker.next(&owner(), At(70))).unwrap(),
        Some(Todo::Ask(..))
    ));
}

#[test]
fn absence_of_a_live_successor_costs_no_comparison() {
    let (f, engine, _, _) = redraw("서울");
    f.seat.withdraw("second");
    assert!(block(engine.next(&owner(), At(70))).unwrap().is_none());
    let old = f.list().claims.pop().unwrap();
    assert_eq!(old.claim.text, "I live in Oslo.");
    assert!(old.undecided.is_empty() && old.replaced_by.is_none());
}

#[test]
fn exhausted_pair_does_not_block_independent_period_turns() {
    let (f, engine, _, corrected) = redraw("서울");
    let Some(Todo::Ask(step, _)) = block(engine.next(&owner(), At(60))).unwrap() else {
        panic!()
    };
    write(&*f.seat, &step.key.0, engine.give_up(&step));
    let worker = engine.with_thought(Arc::new(Period));
    let Some(Todo::Ready(turn, _)) = block(worker.next(&owner(), At(70))).unwrap() else {
        panic!("independent turn blocked")
    };
    assert!(turn.key.0.starts_with("turn/2/period/"));
    assert!(turn.basis.contains(&record(1)));
    assert!(!turn.basis.contains(&record(corrected)));
    let rows = f.list().claims;
    assert_eq!(rows[2].undecided, [corrected]);
    assert!(!turn.basis.contains(&record(rows[2].seq)));
}

#[test]
fn advice_waits_for_a_redrawn_pair_to_be_resolved() {
    let (f, engine, _, corrected) = redraw("I live in Seoul.");
    let advice = crate::mind::hypothesis::Method::Suggest {
        text: "Offer local transit".into(),
        sources: vec![corrected],
        hypothesis: None,
    };
    write(&*f.seat, "method/1/transit", vec![advice.proposal(At(60))]);
    assert!(
        block(engine.suggestions(&owner(), At(70)))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_deferred_comparison_leaves_other_work_selectable() {
    let (f, _, view, _) = redraw("I live in Seoul.");
    let past = Arc::new(Published::default());
    let mut surviving = Journal::new("surviving", "I live in Oslo.");
    surviving.0.source.revision += 1;
    past.push(&surviving);
    past.push(&f.journal);
    past.push(&Journal::new("new", "I also like hiking."));
    let engine = Engine::new(f.seat.clone(), past, view, "test".into());
    let (work, _) = block(engine.ready_with_follow(&owner(), 4)).unwrap();
    let [Todo::Ask(pair, _)] = work.as_slice() else {
        panic!("expected a single comparison")
    };
    assert!(pair.key.0.starts_with("compare/"));
    let (next, _) = block(engine.ready_excluding(&owner(), 4, &[pair.key.clone()].into())).unwrap();
    assert!(matches!(next.as_slice(), [Todo::Ask(step, _)] if step.key.0.starts_with("form/")));
}
