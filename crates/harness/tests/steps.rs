// SPDX-License-Identifier: AGPL-3.0-only
//! Steps move on evidence, and nothing else moves them.
use psys_harness::{
    Blocker, Card, Ending, Envelope, Event, Fault, Halt, Input, Ledger, Method, Outcome, Plan,
    PlanError, Refusal, Reports, Route, Slot, State, Step, Target, Verdict, Why,
};

/// Research a table, write a letter from it, check the letter, send it.
fn letter() -> Plan {
    Plan {
        envelope: Envelope::new(
            Route::method(Method::Write, Some(Target::Document)),
            "Tell the harbour what the repairs cost",
        ),
        cards: vec![],
        steps: vec![
            Step::new("send", "Send the letter")
                .needs(&["write", "proofread"])
                .done_when("The harbour office confirmed it (receipt)")
                .outward(),
            Step::new("research", "List the prices")
                .gives(Slot::form("prices", &["item", "source"])),
            Step::new("write", "Write the letter")
                .needs(&["research"])
                .gives(Slot::file("letter"))
                .done_when("The total matches the table (test)"),
            Step::new("proofread", "Look for typing errors")
                .needs(&["write"])
                .done_when("No typing errors are left")
                .optional(),
        ],
    }
}

fn same(input: &Input) -> Option<String> {
    Some(input.digest.clone())
}

fn prices(text: &str) -> Reports {
    Reports {
        handed: vec![Slot::form("prices", &["item", "source"]).inspect(text.as_bytes())],
        ..Reports::default()
    }
}

const GOOD: &str =
    r#"[{"item": "rope", "source": "list 7"}, {"item": "paint", "source": "list 9"}]"#;

fn written(ledger: &Ledger, verdict: Verdict) -> Reports {
    let plan = ledger.plan();
    let step = plan.steps.iter().find(|step| step.id == "write").unwrap();
    Reports {
        handed: vec![step.gives[0].inspect(b"Dear harbour")],
        findings: vec![step.criteria[0].found(verdict, "run 12")],
        said: Some("All good!".into()),
    }
}

fn run(ledger: &mut Ledger, step: &str, ending: Ending, reports: Reports) -> Outcome {
    let attempt = ledger.start(step, same).unwrap().attempt;
    ledger.end(step, attempt, ending, reports).unwrap()
}

/// Everything up to the letter, with the proofreading left out.
fn ready_to_send() -> Ledger {
    let mut ledger = Ledger::new(letter()).unwrap();
    run(&mut ledger, "research", Ending::Done, prices(GOOD));
    let letter = written(&ledger, Verdict::Met);
    run(&mut ledger, "write", Ending::Done, letter);
    ledger
        .skip("proofread", "the clerk reads it anyway")
        .unwrap();
    ledger
}

fn receipt(ledger: &Ledger) -> Reports {
    let plan = ledger.plan();
    let send = plan.steps.iter().find(|step| step.id == "send").unwrap();
    Reports {
        findings: vec![send.criteria[0].met("harbour-office/88")],
        ..Reports::default()
    }
}

/// What a new process reads back.
fn reopened(ledger: &Ledger) -> Ledger {
    let saved: Vec<_> = ledger
        .events()
        .iter()
        .map(|event| serde_json::to_string(event).unwrap())
        .collect();
    let read = saved.iter().map(|line| serde_json::from_str(line).unwrap());
    Ledger::replay(read).unwrap()
}

#[test]
fn a_full_run_asks_for_nothing_extra_and_stays_open_for_the_core() {
    let mut ledger = ready_to_send();
    assert_eq!(ledger.ready(), ["send"]);
    let sent = receipt(&ledger);
    assert_eq!(run(&mut ledger, "send", Ending::Done, sent), Outcome::Done);
    let standing = ledger.standing();
    assert!(standing.can_be_accepted());
    let why = Why::Reason("the clerk reads it anyway".into());
    assert_eq!(standing.skipped, [("proofread".into(), why)]);
}

#[test]
fn a_form_with_a_gap_names_it_and_stops_the_next_step() {
    let mut ledger = Ledger::new(letter()).unwrap();
    let gap = r#"[{"item": "rope", "source": "list 7"}, {"item": "paint", "source": " "}]"#;
    let outcome = run(&mut ledger, "research", Ending::Done, prices(gap));
    let Outcome::Failed(faults) = outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(faults[0].to_string(), "prices: source in row 2");
    assert!(faults[0].is_form());
    assert_eq!(ledger.state("write"), Some(State::Waiting));
    assert_eq!(
        ledger.start("write", same),
        Err(Refusal::NotReady("write".into()))
    );
    // The step that made it hears what was missing.
    ledger.again("research").unwrap();
    assert_eq!(ledger.start("research", same).unwrap().faults, faults);
}

#[test]
fn the_next_step_gets_a_name_and_a_version_and_the_right_form_is_not_the_right_content() {
    let mut ledger = Ledger::new(letter()).unwrap();
    run(&mut ledger, "research", Ending::Done, prices(GOOD));
    let assignment = ledger.start("write", same).unwrap();
    assert_eq!(
        assignment.inputs,
        [Input {
            step: "research".into(),
            name: "prices".into(),
            digest: psys_harness::digest(GOOD.as_bytes()),
        }]
    );
    let wrong = written(&ledger, Verdict::NotMet);
    let outcome = ledger.end("write", 1, Ending::Done, wrong).unwrap();
    let Outcome::Failed(faults) = outcome else {
        panic!("{outcome:?}");
    };
    assert!(faults.iter().all(|fault| !fault.is_form()), "{faults:?}");
    assert!(ledger.reports("write").unwrap().handed[0].gaps.is_empty());
}

#[test]
fn evidence_that_changed_or_is_gone_stops_the_next_step() {
    let mut ledger = Ledger::new(letter()).unwrap();
    run(&mut ledger, "research", Ending::Done, prices(GOOD));
    for now in [None, Some("other".to_string())] {
        let refused = ledger.start("write", |_| now.clone()).unwrap_err();
        assert_eq!(
            refused.to_string(),
            "prices of research is missing or is no longer what was checked"
        );
    }
    assert_eq!(ledger.ready(), ["write"]);
}

#[test]
fn a_step_reported_as_done_without_evidence_shows_as_skipped() {
    let mut ledger = Ledger::new(letter()).unwrap();
    let said = Reports {
        said: Some("I checked every price.".into()),
        ..Reports::default()
    };
    let outcome = run(&mut ledger, "research", Ending::Done, said);
    assert_eq!(outcome, Outcome::Skipped(Why::NoEvidence));
    assert_eq!(ledger.state("write"), Some(State::Waiting));
    assert!(!ledger.standing().can_be_accepted());
}

#[test]
fn a_required_step_cannot_be_talked_away() {
    let mut ledger = Ledger::new(letter()).unwrap();
    assert_eq!(ledger.skip("research", " "), Err(Refusal::NoReason));
    ledger.skip("research", "no time").unwrap();
    assert_eq!(ledger.state("write"), Some(State::Waiting));
    let blocked = Blocker::Step {
        step: "research".into(),
        state: State::Skipped(Why::Reason("no time".into())),
    };
    assert!(ledger.standing().blockers.contains(&blocked));
    ledger.again("research").unwrap();
    assert_eq!(ledger.ready(), ["research"]);
}

#[test]
fn an_optional_step_leaves_its_reason_and_the_work_goes_on() {
    let mut ledger = ready_to_send();
    let assignment = ledger.start("send", same).unwrap();
    assert_eq!(assignment.absent, ["proofread"]);
    assert_eq!(assignment.inputs.len(), 1);
}

/// A required step, an optional one after it, one more, and the last step.
fn chain() -> Plan {
    let step = |id: &str| Step::new(id, "Do it").gives(Slot::file("out"));
    Plan {
        envelope: Envelope::new(Route::method(Method::Change, None), "Mend the pier"),
        cards: vec![],
        steps: vec![
            step("measure"),
            step("sketch").needs(&["measure"]).optional(),
            step("colour").needs(&["sketch"]).optional(),
            step("build").needs(&["colour"]),
        ],
    }
}

fn out(ledger: &Ledger, step: &str) -> Reports {
    let plan = ledger.plan();
    let step = plan.steps.iter().find(|s| s.id == step).unwrap();
    Reports {
        handed: vec![step.gives[0].inspect(b"planks")],
        ..Reports::default()
    }
}

#[test]
fn skipping_optional_steps_early_still_owes_the_required_one_before_them() {
    let mut ledger = Ledger::new(chain()).unwrap();
    ledger.skip("colour", "grey is fine").unwrap();
    ledger.skip("sketch", "we know the pier").unwrap();
    assert_eq!(ledger.ready(), ["measure"]);
    assert_eq!(ledger.state("build"), Some(State::Waiting));
    let refused = Refusal::NotReady("build".into());
    assert_eq!(ledger.start("build", same), Err(refused));
    // Leaving the required step out as well opens nothing.
    ledger.skip("measure", "no time").unwrap();
    assert_eq!(ledger.ready(), Vec::<&str>::new());
    ledger.again("measure").unwrap();

    let found = out(&ledger, "measure");
    run(&mut ledger, "measure", Ending::Done, found);
    assert_eq!(reopened(&ledger).ready(), ["build"]);
    let found = out(&ledger, "build");
    run(&mut ledger, "build", Ending::Done, found);
    assert!(ledger.standing().can_be_accepted());
}

#[test]
fn a_ledger_from_before_that_rule_is_still_read() {
    let mut events = Ledger::new(chain()).unwrap().events().to_vec();
    for step in ["sketch", "colour"] {
        events.push(Event::Skipped {
            step: step.into(),
            reason: "no time".into(),
        });
    }
    let build = || "build".to_owned();
    events.push(Event::Started {
        step: build(),
        attempt: 1,
    });
    let mut ledger = Ledger::replay(events).unwrap();
    assert_eq!(ledger.state("build"), Some(State::Running));
    let found = out(&ledger, "build");
    ledger.end("build", 1, Ending::Done, found).unwrap();
    // Its evidence counts once the step it jumped over has passed.
    assert_eq!(ledger.state("build"), Some(State::Waiting));
    assert!(!ledger.standing().can_be_accepted());
    let found = out(&ledger, "measure");
    run(&mut ledger, "measure", Ending::Done, found);
    assert_eq!(ledger.state("build"), Some(State::Done));
    assert!(reopened(&ledger).standing().can_be_accepted());
}

#[test]
fn another_kind_of_proof_or_one_without_a_source_proves_nothing() {
    let mut ledger = Ledger::new(letter()).unwrap();
    run(&mut ledger, "research", Ending::Done, prices(GOOD));
    let good = written(&ledger, Verdict::Met);
    let mut judged = good.clone();
    judged.findings[0].criterion.proof = psys_harness::Proof::Judgment;
    let mut bare = good.clone();
    bare.findings[0].source.clear();
    for reports in [judged, bare] {
        let outcome = run(&mut ledger, "write", Ending::Done, reports);
        let unproved = Fault::Unproved("The total matches the table (test)".into());
        assert_eq!(outcome, Outcome::Failed(vec![unproved]));
        ledger.again("write").unwrap();
    }
    // One bad run outweighs a good one.
    let mut both = good;
    let mut bad = both.findings[0].clone();
    bad.verdict = Verdict::NotMet;
    both.findings.push(bad);
    assert!(matches!(
        run(&mut ledger, "write", Ending::Done, both),
        Outcome::Failed(_)
    ));
}

#[test]
fn a_file_and_a_test_run_never_stand_in_for_one_another() {
    let mut plan = letter();
    plan.steps = vec![
        Step::new("write", "Write the letter")
            .done_when("The letter is in the folder (file)")
            .done_when("The total matches the table (test)"),
    ];
    let [file, test] = [0, 1].map(|at| plan.steps[0].criteria[at].clone());
    let (text, sent) = (file.text.clone(), test.text.clone());
    let mut ledger = Ledger::new(plan).unwrap();
    let mut end = |findings| {
        let reports = Reports {
            findings,
            ..Reports::default()
        };
        let outcome = run(&mut ledger, "write", Ending::Done, reports);
        ledger.again("write").unwrap();
        outcome
    };
    let letter = Some(b"Dear harbour".as_slice());
    let swapped = vec![file.tested(true, "run 12"), test.file(letter)];
    let only_file = vec![file.file(letter), test.file(letter)];
    let only_test = vec![file.tested(true, "run 12"), test.tested(true, "run 12")];
    let proper = vec![file.file(letter), test.tested(true, "run 12")];
    let empty = vec![file.file(Some(b"")), test.tested(true, "run 12")];
    let unproved = |line: &str| Fault::Unproved(line.into());
    // Nothing that was owed is there, so the step shows as skipped.
    assert_eq!(end(swapped), Outcome::Skipped(Why::NoEvidence));
    assert_eq!(end(only_file), Outcome::Failed(vec![unproved(&sent)]));
    assert_eq!(end(only_test), Outcome::Failed(vec![unproved(&text)]));
    assert_eq!(end(empty), Outcome::Failed(vec![Fault::NotMet(text)]));
    assert_eq!(end(proper), Outcome::Done);
}

#[test]
fn a_crash_repeats_only_the_step_it_hit() {
    let mut ledger = Ledger::new(letter()).unwrap();
    run(&mut ledger, "research", Ending::Done, prices(GOOD));
    let lost = ledger.start("write", same).unwrap();
    let mut next = reopened(&ledger);
    assert_eq!(next.states(), ledger.states());
    // Whoever opens it again knows what the running step was started with.
    assert_eq!(next.assignment("write").as_ref(), Some(&lost));
    assert_eq!(next.assignment("research"), None);
    assert_eq!(next.recover().unwrap(), ["write"]);
    assert_eq!(next.state("research"), Some(State::Done));
    assert_eq!(next.ready(), ["write"]);
    let again = next.start("write", same).unwrap();
    assert_eq!(again.attempt, 2);
    // The lost worker answers after all.
    let late = written(&next, Verdict::Met);
    assert_eq!(
        next.end("write", lost.attempt, Ending::Done, late),
        Err(Refusal::Late("write".into()))
    );
}

#[test]
fn an_act_without_a_receipt_is_looked_up_before_it_runs_again() {
    // A crash, a worker that does not know, and one that only says "sent".
    for ending in [None, Some(Ending::Unknown), Some(Ending::Done)] {
        let mut ledger = ready_to_send();
        ledger.start("send", same).unwrap();
        if let Some(ending) = ending {
            ledger.end("send", 1, ending, Reports::default()).unwrap();
        }
        let mut ledger = reopened(&ledger);
        ledger.recover().unwrap();
        assert_eq!(ledger.state("send"), Some(State::OutcomeUnknown));
        assert!(ledger.ready().is_empty());
        let unknown = Refusal::Unknown("send".into());
        assert_eq!(ledger.start("send", same), Err(unknown.clone()));
        assert_eq!(ledger.again("send"), Err(unknown.clone()));
        assert_eq!(ledger.skip("send", "tired"), Err(unknown));

        // Looking without finding anything out changes nothing.
        let state = ledger.settle("send", Some(Reports::default())).unwrap();
        assert_eq!(state, State::OutcomeUnknown);

        let mut never = ledger.clone();
        assert_eq!(never.settle("send", None).unwrap(), State::Ready);
        let sent = receipt(&ledger);
        assert_eq!(ledger.settle("send", Some(sent)).unwrap(), State::Done);
        assert!(ledger.standing().can_be_accepted());
    }
}

#[test]
fn a_stop_counts_only_when_every_running_step_has_ended() {
    let mut ledger = Ledger::new(letter()).unwrap();
    ledger.start("research", same).unwrap();
    assert_eq!(ledger.stop(), Halt::Stopping);
    assert_eq!(ledger.state("research"), Some(State::Stopping));
    assert_eq!(ledger.resume(), Err(Refusal::Running));
    ledger
        .end("research", 1, Ending::Stopped, Reports::default())
        .unwrap();
    assert_eq!(ledger.halt(), Halt::Stopped);
    assert!(ledger.ready().is_empty());
    assert_eq!(ledger.start("research", same), Err(Refusal::Stopped));
    ledger.resume().unwrap();
    assert_eq!(ledger.ready(), ["research"]);
}

#[test]
fn a_failure_goes_back_to_its_cause_and_what_rested_on_it_runs_again() {
    let mut ledger = ready_to_send();
    ledger.again("proofread").unwrap();
    let line = ledger.plan().steps[3].criteria[0].found(Verdict::NotMet, "reader 2");
    let reports = Reports {
        findings: vec![line],
        ..Reports::default()
    };
    run(&mut ledger, "proofread", Ending::Done, reports);
    assert_eq!(
        ledger.send_back("write", "proofread"),
        Err(Refusal::NotTheCause {
            step: "proofread".into(),
            found_by: "write".into()
        })
    );
    ledger.send_back("proofread", "research").unwrap();
    assert_eq!(ledger.ready(), ["research"]);
    assert_eq!(ledger.state("write"), Some(State::Waiting));
    let assignment = ledger.start("research", same).unwrap();
    assert_eq!(
        assignment.faults,
        [Fault::NotMet("No typing errors are left".into())]
    );
    ledger
        .end("research", 2, Ending::Done, prices(GOOD))
        .unwrap();
    assert_eq!(ledger.ready(), ["write"]);
    assert_eq!(reopened(&ledger).states(), ledger.states());
}

#[test]
fn a_message_that_went_out_is_not_sent_again_when_its_source_changes() {
    let mut ledger = ready_to_send();
    let sent = receipt(&ledger);
    run(&mut ledger, "send", Ending::Done, sent);
    ledger.again("write").unwrap();
    let letter = written(&ledger, Verdict::Met);
    run(&mut ledger, "write", Ending::Done, letter);
    assert!(ledger.ready().is_empty());
    assert_eq!(ledger.state("send"), Some(State::Done));
    assert_eq!(
        ledger.standing().blockers,
        [Blocker::Outdated {
            step: "send".into()
        }]
    );
    // Sending it anew takes a decision.
    ledger.again("send").unwrap();
    assert_eq!(ledger.ready(), ["send"]);
}

#[test]
fn independent_steps_are_ready_together() {
    let mut plan = letter();
    plan.steps = ["left", "right"]
        .map(|id| Step::new(id, "Review one half").gives(Slot::file("notes")))
        .into();
    plan.steps.push(
        Step::new("join", "Join them")
            .needs(&["left", "right"])
            .gives(Slot::file("report")),
    );
    let mut ledger = Ledger::new(plan).unwrap();
    assert_eq!(ledger.ready(), ["left", "right"]);
    ledger.start("left", same).unwrap();
    assert_eq!(ledger.ready(), ["right"]);
}

#[test]
fn a_plan_with_a_hole_is_refused_by_name_before_anything_starts() {
    let refused = |change: fn(&mut Plan)| {
        let mut plan = letter();
        change(&mut plan);
        match Ledger::new(plan) {
            Err(Refusal::Plan(error)) => error,
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(refused(|plan| plan.steps.clear()), PlanError::Empty);
    assert_eq!(
        refused(|plan| plan.steps[1].needs.push("send".into())),
        PlanError::Cycle(vec![
            "proofread".into(),
            "research".into(),
            "send".into(),
            "write".into()
        ])
    );
    assert_eq!(
        refused(|plan| plan.steps[1].gives.clear()),
        PlanError::NoEvidence("research".into())
    );
    assert_eq!(
        refused(|plan| plan.steps[0].criteria.clear()),
        PlanError::NoEvidence("send".into())
    );
    assert_eq!(
        refused(|plan| plan.steps[0].criteria[0].proof = psys_harness::Proof::Check),
        PlanError::NoReceipt("send".into())
    );
    assert_eq!(
        refused(|plan| plan.steps[0].needs.push("stamp".into())),
        PlanError::Unknown {
            step: "send".into(),
            needs: "stamp".into()
        }
    );
    assert_eq!(
        refused(|plan| {
            plan.envelope = Envelope::new(Route::method(Method::Review, None), "Look only");
        }),
        PlanError::Reach("send".into())
    );
}

fn cards() -> Plan {
    let mut plan = letter();
    plan.cards = vec![Card {
        id: "harbour/costs".into(),
        done_when: vec!["The total matches the table (test)".into()],
    }];
    plan.steps[2] = plan.steps[2].clone().card("harbour/costs");
    plan
}

#[test]
fn a_card_without_a_step_is_named_first_and_its_state_is_read_from_the_evidence() {
    let mut plan = cards();
    plan.cards.push(Card {
        id: "harbour/thanks".into(),
        done_when: vec![],
    });
    let missing = PlanError::Cards(vec!["harbour/thanks".into()]);
    assert_eq!(Ledger::new(plan).unwrap_err(), Refusal::Plan(missing));

    let mut plan = cards();
    plan.cards[0]
        .done_when
        .push("It fits on one page (check)".into());
    let missing = PlanError::Lines(vec!["harbour/costs: It fits on one page (check)".into()]);
    assert_eq!(Ledger::new(plan).unwrap_err(), Refusal::Plan(missing));

    // A step that may be left out cannot be the only one to prove a line.
    let mut plan = cards();
    plan.steps[2] = plan.steps[2].clone().optional();
    let missing = PlanError::Lines(vec![
        "harbour/costs: The total matches the table (test)".into(),
    ]);
    assert_eq!(Ledger::new(plan).unwrap_err(), Refusal::Plan(missing));
    let mut plan = letter();
    plan.envelope.criteria = plan.steps[3].criteria.clone();
    let missing = PlanError::Lines(vec!["No typing errors are left".into()]);
    assert_eq!(Ledger::new(plan).unwrap_err(), Refusal::Plan(missing));

    let mut ledger = Ledger::new(cards()).unwrap();
    assert!(!ledger.cards()[0].proved());
    run(&mut ledger, "research", Ending::Done, prices(GOOD));
    let letter = written(&ledger, Verdict::Met);
    run(&mut ledger, "write", Ending::Done, letter);
    assert!(ledger.cards()[0].proved());
    assert_eq!(reopened(&ledger).cards(), ledger.cards());
    ledger.again("research").unwrap();
    assert!(!ledger.cards()[0].proved(), "its source is open again");
}

#[test]
fn a_second_look_that_was_left_out_does_not_hold_a_proved_card_back() {
    let mut plan = cards();
    let line = "The total matches the table (test)";
    plan.steps[3] = plan.steps[3].clone().done_when(line).card("harbour/costs");
    let mut ledger = Ledger::new(plan).unwrap();
    run(&mut ledger, "research", Ending::Done, prices(GOOD));
    ledger.skip("proofread", "one check is enough").unwrap();
    assert!(!ledger.cards()[0].proved(), "a skip proves nothing");
    let letter = written(&ledger, Verdict::Met);
    run(&mut ledger, "write", Ending::Done, letter);
    assert!(ledger.cards()[0].proved());
}

#[test]
fn a_ledger_that_skips_a_line_is_not_read() {
    let ledger = ready_to_send();
    let mut events = ledger.events().to_vec();
    events.remove(1);
    assert!(Ledger::replay(events).is_err());
    assert_eq!(
        Ledger::replay([Event::Resumed]).unwrap_err(),
        Refusal::NoPlan
    );
}
