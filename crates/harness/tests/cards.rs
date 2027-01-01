// SPDX-License-Identifier: AGPL-3.0-only
//! What a card shows follows from the evidence alone.
use proptest::prelude::*;
use psys_harness::{
    Card, Ending, Envelope, Input, Ledger, Method, Plan, Reports, Route, Slot, State, Step, Verdict,
};

const LINE: &str = "The total matches the table (test)";
const IDS: [&str; 4] = ["a", "b", "c", "d"];

fn plan(optional: u8) -> Plan {
    let steps = IDS.iter().enumerate().map(|(at, id)| {
        let step = Step::new(id, "work").gives(Slot::file("out"));
        let step = step.done_when(LINE).card("costs");
        // One of them has to run, or nobody would owe the line.
        match at > 0 && optional >> at & 1 == 1 {
            true => step.optional(),
            false => step,
        }
    });
    let card = Card {
        id: "costs".into(),
        done_when: vec![LINE.into()],
    };
    Plan {
        envelope: Envelope::new(Route::method(Method::Change, None), "goal"),
        cards: vec![card],
        steps: steps.collect(),
    }
}

fn same(input: &Input) -> Option<String> {
    Some(input.digest.clone())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// A card is proved by every step that has to run and by no skipped one. A
    /// step that may be left out counts only once it ran.
    #[test]
    fn a_card_is_proved_by_what_ran_and_held_back_by_what_must_run(
        optional in any::<u8>(),
        moves in prop::collection::vec((0u8..6, 0usize..4, 0usize..3), 0..24),
    ) {
        let mut ledger = Ledger::new(plan(optional)).unwrap();
        // The last verdict that a finished step gave.
        let mut found = [None; 4];
        for (kind, at, verdict) in moves {
            let step = IDS[at];
            match kind {
                0..=3 => {
                    let Ok(started) = ledger.start(step, same) else { continue };
                    let verdict = [Verdict::Met, Verdict::Met, Verdict::NotMet][verdict];
                    let of = ledger.plan().steps[at].clone();
                    let reports = Reports {
                        handed: vec![of.gives[0].inspect(b"text")],
                        findings: of.criteria.iter().map(|c| c.found(verdict, "run")).collect(),
                        ..Reports::default()
                    };
                    ledger.end(step, started.attempt, Ending::Done, reports).unwrap();
                    found[at] = Some(verdict);
                }
                4 => drop(ledger.skip(step, "one check is enough")),
                _ => drop(ledger.again(step)),
            }
            let states = ledger.states();
            let state = |at: usize| states.iter().find(|(id, _)| *id == IDS[at]).unwrap().1.clone();
            let met = |at: usize| state(at) == State::Done && found[at] == Some(Verdict::Met);
            let left_out = |at: usize| matches!(state(at), State::Skipped(_))
                && ledger.plan().steps[at].optional;
            let expected = (0..4).all(|at| met(at) || left_out(at));
            let card = &ledger.cards()[0];
            prop_assert_eq!(card.proved(), expected, "{:?}", states);
            prop_assert!(!card.proved() || (0..4).any(met), "a skip proves nothing");
        }
    }
}
