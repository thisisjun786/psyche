// SPDX-License-Identifier: AGPL-3.0-only
use super::*;

fn words(words: &str) -> Result<Request, &'static str> {
    parse(&words.split(' ').map(String::from).collect::<Vec<_>>())
}

#[test]
fn the_command_line_names_a_file_a_matter_or_a_comparison() {
    let ask = words("advise question.json --sessions here").unwrap();
    assert_eq!(ask.action, Action::Ask("question.json".into()));
    assert_eq!(ask.sessions, Some("here".into()));
    assert_eq!(words("advise -").unwrap().action, Action::Ask("-".into()));
    let forget = words("advise forget move-1a2b3c4d").unwrap().action;
    assert_eq!(forget, Action::Forget("move-1a2b3c4d".into()));
    let pair = words("advise pair cases.json").unwrap().action;
    assert_eq!(pair, Action::Pair("cases.json".into(), MAX_CALLS));
    let pair = words("advise pair cases.json --max-calls 9")
        .unwrap()
        .action;
    assert_eq!(pair, Action::Pair("cases.json".into(), 9));
    for wrong in [
        "advise",
        "advise pair",
        "advise forget",
        "advise a b",
        "advise a --max-calls 9",
        "advise pair a --max-calls 0",
        "advise pair a --sessions here",
        "advise a --fast",
    ] {
        assert!(words(wrong).is_err(), "{wrong}");
    }
}

fn question(value: Value) -> Question {
    serde_json::from_value(value).unwrap()
}

fn owner(product: &str) -> Owner {
    Owner::new(product, "local", "advisory").unwrap()
}

#[test]
fn evidence_is_dealt_out_unless_the_file_says_who_has_it() {
    let now = psys_types::At(7);
    let to = |question: &Question| -> Vec<Vec<String>> {
        let evidence = question
            .matter(ROOM, &owner("psyche"), now)
            .evidence
            .into_iter();
        evidence.map(|item| item.to).collect()
    };
    let item = |id: &str| json!({"id":id,"text":id});
    let ask = |evidence: Value| question(json!({"id":"q","question":"Go?","evidence":evidence}));
    let three = ask(json!([item("a"), item("b"), item("c")]));
    assert_eq!(to(&three), [["first"], ["second"], ["first"]]);
    // One piece cannot make two opinions, so the room will decline.
    assert_eq!(to(&ask(json!([item("a")]))), [[""; 0]]);
    let named = ask(json!([{"id":"a","text":"a","to":["second"]}, item("b")]));
    assert_eq!(to(&named), [vec!["second".to_owned()], vec![]]);

    // The same words are the same matter whenever they are asked, and other words are not.
    let id = three.matter(ROOM, &owner("psyche"), now).id;
    assert_eq!(
        three.matter(ROOM, &owner("psyche"), psys_types::At(8)).id,
        id
    );
    assert_ne!(
        ask(json!([item("a"), item("b")]))
            .matter(ROOM, &owner("psyche"), now)
            .id,
        id
    );
    // Two products can ask the same. Neither can withdraw it from the other.
    let own = three.matter(ROOM, &owner("psyche"), now).sources();
    let other = three.matter(ROOM, &owner("other"), now).sources();
    assert!(own.iter().all(|source| !other.contains(source)));
}

#[test]
fn both_sides_are_scored_by_the_same_words() {
    let expect: Vec<Expected> = serde_json::from_value(json!([
        {"id":"fee","any":["300 euros","the fee"]},
        {"id":"notice","any":["30 days"]},
        {"id":"backup","any":["backup"]}
    ]))
    .unwrap();
    let point = |claim: &str, quote: &str, grounded: bool| json!({"claim":claim,"evidence":["a"],"quote":quote,"grounded":grounded});
    let advice: Advice = serde_json::from_value(json!({
        "answer":"Wait.",
        "points":[point("It costs  300\nEuros.", "costs", true)],
        // The words stand only in a quote that is not in the evidence.
        "conditions":[point("Give notice.", "30 days before", false)],
        "disputes":[],"unknowns":["Whether there is a backup."]
    }))
    .unwrap();
    let score = score(&expect, Some(&advice));
    assert_eq!(score.missed, ["notice", "backup"]);
    assert_eq!((score.ungrounded, score.points), (1, 2));
    // No answer misses everything and claims nothing.
    let none = super::score(&expect, None);
    assert_eq!((none.missed.len(), none.ungrounded), (3, 0));
}

#[test]
fn cost_is_compared_in_money_when_both_are_known() {
    let spent = |tokens, cost_micros| Spent {
        calls: 1,
        tokens,
        cost_micros,
        ..Spent::default()
    };
    let share = |own: Spent, other| (own.share(other) * 100.0).round();
    assert_eq!(share(spent(10, Some(5)), spent(99, Some(5))), 100.0);
    assert_eq!(share(spent(99, Some(4)), spent(10, Some(5))), 80.0);
    assert_eq!(share(spent(99, None), spent(99, Some(5))), 100.0);
    assert_eq!(share(spent(50, Some(9)), spent(100, None)), 50.0);
    // It goes on only while that brings the two closer.
    let room = spent(300, None);
    assert!(Spent::default().another(room));
    assert!(spent(150, None).another(room));
    assert!(spent(190, None).another(room), "380 is closer than 190");
    assert!(!spent(250, None).another(room), "500 is further off");
    assert!(!spent(300, None).another(room) && !spent(500, None).another(room));
    assert!(SAME.contains(&spent(250, None).share(room)));
    assert!(!SAME.contains(&spent(500, None).share(room)));
}

#[test]
fn the_kinds_of_tokens_add_up_and_silence_is_not_zero() {
    let send = |input, cache_read, output| Usage {
        input,
        cache_read,
        output,
        ..Usage::default()
    };
    let sends = [
        send(Some(5), None, Some(2)),
        // Turned away, or lost on the way.
        Usage::default(),
        send(Some(7), Some(0), None),
    ];
    let parts = Parts::of(&sends);
    let expected = json!({"input":12,"cached_read":0,"cache_write":null,"output":2});
    assert_eq!(json!(parts), expected);
    assert_eq!(parts.plus(Parts::default()), parts);
    assert_eq!(Parts::of(&[]), Parts::default());
}

#[test]
fn the_sample_cases_can_be_grounded_and_give_each_member_something_else() {
    let cases: Vec<Question> =
        serde_json::from_str(include_str!("../../../evaluation/advisory/cases.json")).unwrap();
    assert!((3..=5).contains(&cases.len()), "a pilot");
    for case in &cases {
        let plain = |text: &str| text.to_lowercase();
        let all: String = case.evidence.iter().map(|item| plain(&item.text)).collect();
        assert!(!case.expect.is_empty());
        for expected in &case.expect {
            // Every expected condition stands in the evidence in at least one of its words.
            let stands = expected.any.iter().any(|words| all.contains(&plain(words)));
            assert!(stands, "{}/{}", case.id, expected.id);
            let given = plain(&case.question);
            assert!(
                !expected
                    .any
                    .iter()
                    .any(|words| given.contains(&plain(words)))
            );
        }
        let matter = case.matter(ROOM, &owner("psyche"), psys_types::At(0));
        for member in &case.members {
            assert!(
                matter
                    .evidence
                    .iter()
                    .any(|item| item.to == [member.id.clone()])
            );
        }
    }
}
