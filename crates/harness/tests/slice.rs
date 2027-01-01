// SPDX-License-Identifier: AGPL-3.0-only
//! A worker gets its own piece of the work and nothing else.
use psys_harness::{
    Ask, Ending, Envelope, Ledger, Method, Page, Plan, Reach, Reports, Route, Slice, Slot, Step,
    Target, Wider,
};

fn whole(method: Method) -> Envelope {
    let mut envelope = Envelope::new(Route::method(method, None), "Repair the crane");
    envelope.scope = vec!["yard/crane".into(), "manual.pdf".into()];
    envelope.stop = vec!["the crane moves by itself".into()];
    envelope
}

#[test]
fn a_worker_gets_its_own_piece_and_nothing_of_the_others() {
    let plan = Plan {
        envelope: whole(Method::Change),
        cards: vec![],
        steps: vec![
            Step::new("look", "List the worn parts").gives(Slot::form("parts", &["part"])),
            Step::new("order", "Order the parts")
                .needs(&["look"])
                .gives(Slot::file("order"))
                .done_when("Every worn part is on the order (check)"),
            Step::new("secret", "Plan the surprise party").gives(Slot::file("cake")),
        ],
    };
    let mut ledger = Ledger::new(plan).unwrap();
    ledger.start("look", |_| None).unwrap();
    let handed = Slot::form("parts", &["part"]).inspect(br#"{"part": "hook"}"#);
    let digest = handed.digest.clone();
    let reports = Reports {
        handed: vec![handed],
        said: Some("I also saw a seagull".into()),
        ..Reports::default()
    };
    ledger.end("look", 1, Ending::Done, reports).unwrap();
    let assignment = ledger
        .start("order", |input| Some(input.digest.clone()))
        .unwrap();
    let page = |name: &str| Page {
        name: name.into(),
        revision: "r1".into(),
        text: format!("How to {name}"),
    };
    let ask = Ask::new(Route::method(Method::Write, Some(Target::Transaction)));
    let slice = ledger.slice(&assignment, ask).unwrap();
    let three = vec![page("a"), page("b"), page("c")];
    // A worker takes as many skills as its step needs.
    assert_eq!(slice.clone().with(None, three).skills.len(), 3);
    let slice = slice.with(Some(page("purchasing")), vec![page("compare")]);
    let text = slice.text();
    for part in [
        "Order the parts",
        "This is one piece of: Repair the crane",
        &format!("parts from look ({digest})"),
        "Every worn part is on the order (check)",
        "the crane moves by itself",
        "# purchasing (r1)",
        "How to compare",
    ] {
        assert!(text.contains(part), "{part} is missing:\n{text}");
    }
    for other in ["surprise", "cake", "seagull", "worn parts"] {
        assert!(!text.contains(other), "{other} leaked:\n{text}");
    }
    assert_eq!(text, slice.text());
}

#[test]
fn a_step_that_asks_for_more_than_the_goal_has_gets_no_envelope() {
    let plan = Plan {
        envelope: whole(Method::Diagnose).with_reach(Reach::Probe).unwrap(),
        cards: vec![],
        steps: vec![Step::new("look", "Find the worn part").gives(Slot::file("part"))],
    };
    let mut ledger = Ledger::new(plan).unwrap();
    let assignment = ledger.start("look", |_| None).unwrap();
    let act = Ask::new(Route::method(Method::Change, None));
    let (asked, most) = (Reach::Act, Reach::Probe);
    let refused = ledger.slice(&assignment, act).unwrap_err();
    assert_eq!(refused, Wider::Reach { asked, most });
    let mut elsewhere = Ask::new(Route::method(Method::Find, None));
    elsewhere.scope = vec!["yard/gate".into()];
    let refused = ledger.slice(&assignment, elsewhere).unwrap_err();
    assert_eq!(refused, Wider::Scope("yard/gate".into()));
    let find = Ask::new(Route::method(Method::Find, None));
    let slice = ledger.slice(&assignment, find).unwrap();
    assert_eq!(slice.envelope.reach, Reach::Look);
}

#[test]
fn work_outside_a_plan_gets_a_piece_under_the_same_limits() {
    let whole = whole(Method::Find);
    let ask = || Ask::new(Route::method(Method::Find, None));
    let text = Slice::of(&whole, "gears", "Count the teeth", ask())
        .unwrap()
        .text();
    for part in [
        "Count the teeth",
        "This is one piece of: Repair the crane",
        "yard/crane",
        "the crane moves by itself",
    ] {
        assert!(text.contains(part), "{part} is missing:\n{text}");
    }
    let wide = Ask {
        reach: Some(Reach::Act),
        ..ask()
    };
    let refused = Slice::of(&whole, "gears", "Turn it", wide).unwrap_err();
    let (asked, most) = (Reach::Act, whole.reach);
    assert_eq!(refused, Wider::Reach { asked, most });
}
