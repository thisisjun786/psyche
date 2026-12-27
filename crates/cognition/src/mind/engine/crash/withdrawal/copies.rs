// SPDX-License-Identifier: MIT
use super::*;
use crate::mind::{
    claim::{Moment, Ref, Standing, Verdict},
    ports::Scope,
    thought::{Material, Offer, Question, Thought},
};

struct Compare;

#[test]
fn local_lines_fall_even_when_another_follower_advanced_the_view() {
    let (_dir, seat, worker) = setup();
    let other = Engine::new(
        seat.clone(),
        worker.past.clone(),
        worker.view.clone(),
        "fixture".into(),
    );
    let hits = |word| {
        let view = worker.read_view(&owner()).unwrap();
        block(view.by_words(&owner(), word, Scope::default(), 16)).unwrap()
    };
    block(worker.follow(&owner(), &Cancel::default())).unwrap();
    assert_eq!(hits("cats").len(), 1);
    seat.withdraw("pets");
    block(other.follow(&owner(), &Cancel::default())).unwrap();
    block(worker.follow(&owner(), &Cancel::default())).unwrap();
    assert!(hits("cats").is_empty());
    assert_eq!(hits("Oslo").len(), 1);
}

impl Thought for Compare {
    fn name(&self) -> &str {
        "summary"
    }

    fn settled(&self, m: &Material, now: Moment) -> Offer {
        let id = |k: usize| Ref::from(&super::super::super::record(m.fresh[k].seq));
        Offer {
            verdicts: vec![Verdict {
                earlier: id(0),
                later: id(1),
                standing: Standing::Undecided,
                boundary: None,
                learned_at: now,
            }],
            ..Default::default()
        }
    }

    fn ask(&self, m: &Material, _: Moment) -> Vec<Question> {
        let text = &m.fresh[1].claim.text;
        (0..2)
            .map(|i| Question {
                key: format!("{i}/{text}"),
                input: text.clone(),
                instructions: "Compare the reports.".into(),
                schema: Json("{}".into()),
            })
            .collect()
    }

    fn read(&self, _: &Material, _: &Question, _: &Json, _: Moment) -> Result<Offer, String> {
        Ok(Offer::default())
    }
}

#[test]
fn following_a_withdrawal_erases_copies_even_without_selecting_more_work() {
    let (_dir, seat, engine) = setup();
    let worker = engine.with_thought(Arc::new(Compare));
    advance(&seat, &worker);
    advance(&seat, &worker);
    let Some(Todo::Ready(step, rows)) = block(worker.next(&owner(), NOW)).unwrap() else {
        panic!("expected a comparison")
    };
    write(&seat, step, rows);
    let (step, run) = ask(&worker);
    write(
        &seat,
        step.clone(),
        read(&worker, &step, &run, &Json("{}".into())),
    );
    let (pending, run) = ask(&worker);
    assert!(run.input.contains("cats"));
    let before = snapshot(&seat);
    for kind in [
        kind::CLAIM,
        kind::DOUBT,
        kind::VERDICT,
        kind::LEFT_OUT,
        kind::TURN_INPUT,
    ] {
        assert!(before.rows.iter().any(|r| r.proposal.kind == kind));
    }
    seat.withdraw("pets");
    block(worker.follow(&owner(), &Cancel::default())).unwrap();
    let live = snapshot(&seat);
    assert!(!format!("{live:?}").contains("cats"));
    assert!(live.rows.iter().any(|r| r.proposal.body.0.contains("Oslo")));
    assert!(!live.rows.iter().any(|r| matches!(
        r.proposal.kind.as_str(),
        kind::DOUBT | kind::VERDICT | kind::TURN_INPUT
    )));
    assert!(worker.request(&pending).is_none());
    assert!(
        worker
            .ledgers
            .lock()
            .unwrap()
            .get(&owner())
            .is_none_or(|l| !format!("{:?}{:?}", l.rows, l.done).contains("cats"))
    );
    let view = worker.read_view(&owner()).unwrap();
    assert!(
        block(view.by_words(&owner(), "cats", Scope::default(), 16))
            .unwrap()
            .is_empty()
    );
}
