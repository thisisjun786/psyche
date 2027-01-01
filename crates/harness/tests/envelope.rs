// SPDX-License-Identifier: AGPL-3.0-only
//! A door fixes how far work reaches, and a piece never reaches further.
use psys_harness::{
    Act, Ask, Criterion, Door, Ending, Envelope, Ledger, Method, Page, Place, Plan, Proof, Reach,
    Reports, Route, Slot, Step, Target, Wider,
};

#[test]
fn every_door_goes_with_every_target_and_each_method_has_one_door() {
    let mut routes = std::collections::HashSet::new();
    for door in Door::ALL {
        for target in Target::ALL {
            assert!(routes.insert(Route::door(door, Some(*target))));
        }
        assert!(Method::ALL.iter().any(|method| method.door() == door));
    }
    assert_eq!((routes.len(), Method::ALL.len()), (4 * 7, 9));
    for method in Method::ALL {
        assert_eq!(Route::method(*method, None).opens(), method.door());
        assert_eq!(Method::parse(method.name()), Some(*method));
    }
    for target in Target::ALL {
        assert_eq!(Target::parse(target.name()), Some(*target));
    }
}

#[test]
fn a_route_is_stored_by_name_and_the_older_door_names_still_read() {
    let route = Route::method(Method::Review, Some(Target::Code));
    let text = serde_json::to_string(&route).unwrap();
    assert_eq!(text, r#"{"door":"dc","method":"review","target":"code"}"#);
    let old: Route = serde_json::from_str(&text.replace("dc", "fc")).unwrap();
    assert_eq!(old, route);
    for wrong in [
        r#"{"door":"dx","method":null,"target":null}"#,
        r#"{"door":"DC","method":null,"target":null}"#,
    ] {
        assert!(serde_json::from_str::<Route>(wrong).is_err());
    }
}

#[test]
fn looking_doors_read_freely_and_change_nothing_here() {
    for door in Door::ALL {
        let reach = Reach::of(door);
        assert_eq!(reach.place(Act::Read), Place::Here);
        for act in [Act::Command, Act::Write, Act::Outward] {
            assert_eq!(
                reach.place(act) == Place::Here,
                !door.only_reads(),
                "{door:?} {act:?}"
            );
        }
    }
    assert_eq!(Reach::Probe.place(Act::Command), Place::Copy);
    assert_eq!(Reach::Probe.place(Act::Outward), Place::Nowhere);
    assert_eq!(Reach::Look.place(Act::Command), Place::Nowhere);
}

fn whole(method: Method) -> Envelope {
    let mut envelope = Envelope::new(Route::method(method, None), "Repair the crane");
    envelope.scope = vec!["yard/crane".into(), "manual.pdf".into()];
    envelope.stop = vec!["the crane moves by itself".into()];
    envelope
}

#[test]
fn a_piece_gets_the_goal_and_its_limits_and_never_more_reach() {
    let whole = whole(Method::Change);
    let mut ask = Ask::new(Route::method(Method::Diagnose, Some(Target::Device)));
    ask.reach = Some(Reach::Probe);
    ask.scope = vec!["yard/crane/motor".into()];
    ask.stop = vec!["the motor is hot".into()];
    let piece = whole
        .piece("Find why it stalls", vec![], ask.clone())
        .unwrap();
    assert_eq!(piece.goal, whole.goal);
    assert_eq!(
        piece.stop,
        ["the crane moves by itself", "the motor is hot"]
    );
    assert_eq!(piece.reach, Reach::Probe);

    // A piece of the piece cannot act, whatever door it names.
    let act = piece.piece("Fix it", vec![], Ask::new(Route::door(Door::Dg, None)));
    let (asked, most) = (Reach::Act, Reach::Probe);
    assert_eq!(act, Err(Wider::Reach { asked, most }));
    for outside in [
        "yard",
        "yard/crane2",
        "yard/crane/../gate",
        "manual.pdf.txt",
    ] {
        ask.scope = vec![outside.into()];
        let refused = whole.piece("Look", vec![], ask.clone());
        assert_eq!(refused, Err(Wider::Scope(outside.into())));
    }
    ask.scope.clear();
    assert_eq!(whole.piece("Look", vec![], ask).unwrap().scope, whole.scope);
}

#[test]
fn a_door_widens_only_as_far_as_its_kind_of_work_needs() {
    let open = |method| Envelope::new(Route::method(method, None), "Why is it slow?");
    assert!(open(Method::Diagnose).with_reach(Reach::Probe).is_ok());
    assert!(open(Method::Diagnose).with_reach(Reach::Act).is_err());
    assert!(open(Method::Design).with_reach(Reach::Probe).is_err());
    assert!(open(Method::Change).with_reach(Reach::Look).is_ok());
}

#[test]
fn an_envelope_reads_back_unchanged() {
    let envelope = whole(Method::Change);
    let text = serde_json::to_string(&envelope).unwrap();
    assert_eq!(serde_json::from_str::<Envelope>(&text).unwrap(), envelope);
}

#[test]
fn the_ending_of_a_line_says_how_it_is_proved() {
    for (line, proof) in [
        ("The tests pass (test)", Proof::Test),
        ("It is formatted (check)", Proof::Check),
        ("The report is there (file) ", Proof::File),
        ("The office has it (receipt)", Proof::Receipt),
        ("It reads well", Proof::Judgment),
        ("(test) comes first here", Proof::Judgment),
    ] {
        assert_eq!(Criterion::read(line).proof, proof, "{line}");
    }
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
    assert!(slice.clone().with(None, three).is_err());
    let slice = slice
        .with(Some(page("purchasing")), vec![page("compare")])
        .unwrap();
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
