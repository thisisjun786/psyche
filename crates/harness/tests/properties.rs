// SPDX-License-Identifier: AGPL-3.0-only
//! Whatever a host does and in whatever order, these hold.
use proptest::prelude::*;
use psys_harness::{
    Ending, Envelope, Event, Input, Ledger, Method, Plan, Reports, Route, Slot, State, Step,
    Verdict,
};
use std::collections::BTreeMap;

const IDS: [&str; 5] = ["a", "b", "c", "d", "e"];

/// Each step may need any earlier one. `bits` picks which.
fn plan(bits: [u8; 5], optional: u8, outward: u8) -> Plan {
    let steps = IDS.iter().enumerate().map(|(at, id)| {
        let needs: Vec<_> = (0..at)
            .filter(|n| bits[at] >> n & 1 == 1)
            .map(|n| IDS[n])
            .collect();
        let mut step = Step::new(id, "work").needs(&needs).gives(Slot::file("out"));
        if optional >> at & 1 == 1 {
            step = step.optional();
        }
        if outward >> at & 1 == 1 {
            step = step.done_when("It arrived (receipt)").outward();
        }
        step
    });
    Plan {
        envelope: Envelope::new(Route::method(Method::Change, None), "goal"),
        cards: vec![],
        steps: steps.collect(),
    }
}

fn same(input: &Input) -> Option<String> {
    Some(input.digest.clone())
}

fn reports(ledger: &Ledger, step: &str, quality: u8) -> Reports {
    let of = ledger.plan().steps.iter().find(|s| s.id == step).unwrap();
    let mut reports = Reports::default();
    if quality & 1 == 1 {
        reports.handed = vec![of.gives[0].inspect(&[quality])];
    }
    if quality & 2 == 2 {
        let verdict = [Verdict::Met, Verdict::NotMet, Verdict::Undecided][usize::from(quality) % 3];
        reports.findings = of
            .criteria
            .iter()
            .map(|c| c.found(verdict, "office"))
            .collect();
    }
    reports
}

proptest! {
    #[test]
    fn any_history_replays_to_the_same_state_and_never_repeats_an_act_unasked(
        bits in any::<[u8; 5]>(),
        optional in any::<u8>(),
        outward in any::<u8>(),
        moves in prop::collection::vec((0u8..9, 0usize..5, any::<u8>()), 0..60),
    ) {
        let mut ledger = Ledger::new(plan(bits, optional, outward)).unwrap();
        // Acts that may have happened, until somebody finds out or decides.
        let mut out: BTreeMap<&str, bool> = BTreeMap::new();
        for (kind, at, quality) in moves {
            let step = IDS[at];
            let acts = outward >> at & 1 == 1;
            let before = ledger.events().len();
            let ready = ledger.ready().contains(&step);
            match kind {
                0..=2 => {
                    let started = ledger.start(step, same);
                    prop_assert_eq!(started.is_ok(), ready);
                    if started.is_ok() && acts {
                        prop_assert!(!out.contains_key(step), "{} went out twice", step);
                        out.insert(step, true);
                    }
                }
                3 | 4 => {
                    let attempt = ledger.events().iter().filter(|event| {
                        matches!(event, Event::Started { step: of, .. } if of == step)
                    }).count() as u32;
                    let ending = [Ending::Done, Ending::Done, Ending::Failed, Ending::Stopped, Ending::Unknown]
                        [usize::from(quality >> 3) % 5];
                    let told = reports(&ledger, step, quality);
                    let receipt = told.findings.iter().any(|f| f.verdict == Verdict::Met);
                    let settled = !told.findings.is_empty() && told.findings[0].verdict != Verdict::Undecided;
                    if ledger.end(step, attempt, ending, told).is_ok() && !receipt
                        && (matches!(ending, Ending::Failed | Ending::Stopped) || (ending == Ending::Done && settled))
                    {
                        out.remove(step);
                    }
                }
                5 => {
                    if ledger.again(step).is_ok() {
                        out.remove(step);
                    }
                }
                6 => drop(ledger.skip(step, "no time")),
                7 => {
                    if quality & 1 == 1 { ledger.stop(); } else { drop(ledger.resume()); }
                }
                _ => {
                    ledger.recover().unwrap();
                    if quality & 1 == 1 && ledger.settle(step, None).is_ok() {
                        out.remove(step);
                    }
                }
            }
            prop_assert!(ledger.events().len() >= before);
            // Saved after every change, so a new process may read it at any point.
            let text = serde_json::to_string(ledger.events()).unwrap();
            let events: Vec<Event> = serde_json::from_str(&text).unwrap();
            let next = Ledger::replay(events).unwrap();
            prop_assert_eq!(next.states(), ledger.states());
            prop_assert_eq!(next.halt(), ledger.halt());
            prop_assert_eq!(next.standing(), ledger.standing());

            // Whatever is ready or running rests on steps that passed.
            let states: BTreeMap<_, _> = ledger.states().into_iter().collect();
            for of in &ledger.plan().steps {
                if states[of.id.as_str()] == State::Ready {
                    for needs in &of.needs {
                        let optional = ledger.plan().steps.iter().any(|s| s.id == *needs && s.optional);
                        let passed = match &states[needs.as_str()] {
                            State::Done => true,
                            State::Skipped(_) => optional,
                            _ => false,
                        };
                        prop_assert!(passed, "{} is ready without {}", of.id, needs);
                    }
                }
            }
        }
    }
}
