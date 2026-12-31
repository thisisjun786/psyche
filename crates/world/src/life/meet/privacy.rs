// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psys_outlets::run::Private;
use std::collections::BTreeMap;

fn plant(s: &mut Setting, l: &mut Life) -> Minds {
    let mut minds = minds();
    for (seq, id) in [(41, "kite"), (42, "reed")] {
        let p = s.cast.iter_mut().find(|p| p.id == id).unwrap();
        p.knows = vec![format!("{id}-brief")];
        minds = minds.with(id, |voice| {
            voice.perspective = format!("{id}-sheet");
            for toward in voice.toward.values_mut() {
                toward.closeness = Some(format!("{id}-stance"));
            }
        });
        l.known.insert(
            id.into(),
            vec![Known {
                seq,
                event: seq,
                how: How::TookPart,
                occurred: AT,
                learned: AT,
                place: Some("pier".into()),
                with: vec![],
                what: format!("{id}-past"),
            }],
        );
        l.plans.insert(
            id.into(),
            Plan {
                agents: vec![id.into()],
                aim: format!("{id}-aim"),
                written: None,
                worded: None,
                next: None,
                state: PlanState::Open,
                kept: vec![],
                unanswered: None,
                ended: None,
                trail: vec![],
                changed: 0,
                set: 0,
                by: None,
            },
        );
        l.stays.insert(
            id.into(),
            Stay {
                place: "pier".into(),
                what: Some(format!("{id}-visible")),
                from: AT,
                busy_until: AT + 12345,
                talk_until: 0,
                back_at: 0,
                heading: None,
                plan: None,
            },
        );
        l.days.insert(
            id.into(),
            DayState {
                day: 0,
                awake: true,
                until: AT + HOUR,
                tries: vec![Attempt {
                    at: AT + MINUTE,
                    until: AT + HOUR,
                    place: "cafe".into(),
                    what: format!("{id}-future"),
                    with: vec![],
                    plan: None,
                }],
            },
        );
        let memory = (id.into(), format!("{id}-memory"));
        minds.remembered.push(memory);
    }
    minds
}

fn private(run: &Private, own: &str, other: &str) {
    let all = format!("{} {}", run.instructions, run.input);
    assert!(run.lane.0.ends_with(&format!("/{own}")));
    for field in ["sheet", "brief", "past", "aim", "memory"] {
        assert!(all.contains(&format!("{own}-{field}")), "missing {field}");
    }
    for field in [
        "sheet", "brief", "past", "aim", "memory", "stance", "future",
    ] {
        assert!(!all.contains(&format!("{other}-{field}")), "leaked {field}");
    }
    assert!(all.contains(&format!("{other}-visible")));
    assert!(!all.contains(&(AT + 12345).to_string()));
}

#[test]
fn everyday_is_one_public_exchange_with_two_sheets() {
    let mut s = setting();
    let mut l = fold(
        &s,
        &[("tick".into(), AT, tick(vec![encounter(Meaning::Everyday)]))],
    );
    let notes = plant(&mut s, &mut l);
    let step = due(&s, &l).unwrap();
    let runs = ask(&s, &l, &step, &notes).unwrap();
    assert!(runs.others.is_empty());
    let input = &runs.first.input;
    for id in ["kite", "reed"] {
        assert!(input.contains(&format!("{id}-sheet")));
        assert!(input.contains(&format!("{id}-visible")));
        for field in ["brief", "past", "aim", "memory", "stance", "future"] {
            assert!(!input.contains(&format!("{id}-{field}")));
        }
    }
    assert!(matches!(
        give_up(&s, &l, &step),
        Body::Chat(Chat { what: None, .. })
    ));
    let b = script(&s, &l, &[json!({"what":"They waved."})]).unwrap();
    assert!(matches!(&b,Body::Chat(c) if c.what.as_deref()==Some("They waved.")));
    push(&s, &mut l, &b);
    assert_eq!(due(&s, &l), None);
}

#[test]
fn turns_and_three_closing_runs_keep_minds_separate() {
    let mut s = setting();
    s.rules.turns = 2;
    let mut l = start(&s);
    let notes = plant(&mut s, &mut l);
    for (id, other) in [("kite", "reed"), ("reed", "kite")] {
        let runs = ask(&s, &l, &due(&s, &l).unwrap(), &notes).unwrap();
        assert!(runs.others.is_empty());
        private(&runs.first, id, other);
        if id == "reed" {
            assert!(runs.first.input.contains("first-line"));
            assert!(runs.first.input.contains("waves"));
        }
        let mut v = say(if id == "kite" {
            "first-line"
        } else {
            "second-line"
        });
        v["does"] = json!("waves");
        speak(&s, &mut l, v);
    }
    let runs = ask(&s, &l, &due(&s, &l).unwrap(), &notes).unwrap();
    assert_eq!(runs.others.len(), 2);
    private(&runs.others[0], "kite", "reed");
    private(&runs.others[1], "reed", "kite");
    for run in runs.iter() {
        assert!(run.input.contains("second-line"));
    }
    let witness = format!("{} {}", runs.first.instructions, runs.first.input);
    for field in [
        "-sheet", "-brief", "-past", "-aim", "-memory", "-stance", "-future",
    ] {
        assert!(!witness.contains(field), "witness saw {field}");
    }
}

#[test]
fn a_growing_talk_leaves_the_front_of_the_input_as_it_was() {
    let mut s = setting();
    s.rules.turns = 6;
    s.cast[3].secrets = vec!["Reed sold the tide book.".into()];
    s.cast[3].wants = vec!["A new tide book.".into()];
    let mut l = start(&s);
    let notes = plant(&mut s, &mut l);
    let mut fronts = BTreeMap::<String, String>::new();
    for n in 1..=6 {
        let run = ask(&s, &l, &due(&s, &l).unwrap(), &notes).unwrap().first;
        let input: Value = serde_json::from_str(&run.input).unwrap();
        assert_eq!(input["turn"], n);
        assert_eq!(input["scene"]["turns"].as_array().unwrap().len(), n - 1);
        // Everything that stays, `brief` included, comes before the scene.
        let (front, back) = run.input.split_once("\"scene\":").unwrap();
        let brief = format!("\"brief\":{}", input["brief"]);
        assert!(front.contains(&brief) && !front.contains("\"turns\":"));
        for field in ["toward", "plans", "remembered", "places"] {
            assert!(front.contains(&format!("\"{field}\":")), "{field}");
        }
        assert!(back.contains("\"turns_left\":"));
        let first = fronts.entry(run.lane.0.clone()).or_insert(front.into());
        assert_eq!(first, front);
        speak(&s, &mut l, say(&format!("Line {n}.")));
    }
    assert_eq!(fronts.len(), 2);
}

fn side(spoke: &str) -> Value {
    json!({"spoke":spoke,"told":["I failed."," "],"heard":[{"about":41,"text":"Lost it."},{"about":42,"text":"Found it."}],
        "matters":{"held":[],"new":[{"toward":"ghost","text":"Missing."}]}})
}

#[test]
fn judged_visit_schedules_both_only_after_close() {
    use crate::life::{clock, judge};
    let mut s = setting();
    s.cast.retain(|p| matches!(p.id.as_str(), "kite" | "reed"));
    s.rules.turns = 2;
    for when in [AT + MINUTE, AT + 2 * MINUTE] {
        let mut l = Life::start(&s);
        for id in ["reed", "kite"] {
            let wake = Body::Wake(Wake {
                agent: id.into(),
                day: 0,
                at: AT - HOUR,
                until: AT + 3 * HOUR,
                tries: vec![Attempt {
                    at: AT,
                    until: AT + 1,
                    place: "pier".into(),
                    what: format!("{id} waves"),
                    with: if id == "reed" {
                        vec!["kite".into()]
                    } else {
                        vec![]
                    },
                    plan: None,
                }],
                plans: vec![],
                read: vec![],
                comments: vec![],
                gave_up: false,
            });
            l.apply(
                &s,
                &record(l.seq + 1, &format!("life/{id}/0/wake"), AT - HOUR, &wake),
            )
            .unwrap();
        }
        let next = |life: &Life| clock::next(&s, life, due(&s, life), &[], AT).unwrap();
        assert_eq!(next(&l), Due::Tick { at: AT });
        let tick = Body::Tick(judge::tick(&s, &l, AT));
        l.apply(&s, &record(3, &next(&l).key(), AT, &tick)).unwrap();
        let step = next(&l);
        assert!(matches!(step, Due::Open { .. }));
        let o = read(&s, &l, &step, &[]).unwrap();
        push(&s, &mut l, &o);
        assert!(matches!(next(&l),Due::Turn{agent,n:1,..} if agent=="reed"));
        speak(&s, &mut l, offer(when, "pier"));
        assert!(matches!(next(&l),Due::Turn{agent,n:2,..} if agent=="kite"));
        speak(&s, &mut l, answer(1, true));
        let step = next(&l);
        assert!(matches!(step, Due::Close { .. }));
        assert_eq!(clock::instant(&l, &step), AT);
        let b = script(
            &s,
            &l,
            &[
                json!({"what":"They picked a time."}),
                side("Glad."),
                side("Ready."),
            ],
        )
        .unwrap();
        push(&s, &mut l, &b);
        assert_eq!(due(&s, &l), None);
        assert_eq!(l.now, AT);
        let plan = format!("{}#0", step.key());
        assert_eq!(l.plans[&plan].aim, "check tide");
        for (id, other) in [("kite", "reed"), ("reed", "kite")] {
            assert_eq!(l.stays[id].busy_until, AT + MINUTE);
            let tries = &l.days[id].tries;
            assert_eq!(tries.len(), 1);
            assert_eq!(tries[0].at, when);
            assert_eq!(tries[0].plan.as_ref(), Some(&plan));
            assert_eq!(tries[0].with, [other]);
        }
    }
}

#[test]
fn only_known_mentions_become_the_listeners_hearsay() {
    let mut s = setting();
    s.rules.turns = 2;
    let mut l = start(&s);
    plant(&mut s, &mut l);
    let mut v = say("Lost it.");
    v["mentions"] = json!([41, 42, 999]);
    assert_eq!(speak(&s, &mut l, v).mentions, [41]);
    speak(&s, &mut l, say("Oh."));
    let b = script(
        &s,
        &l,
        &[
            json!({"what":"They spoke."}),
            side("Polite."),
            side("Casual."),
        ],
    )
    .unwrap();
    let Body::Close(c) = &b else { panic!() };
    assert_eq!(c.what.as_deref(), Some("They spoke."));
    assert_eq!(c.sides[0].spoke.as_deref(), Some("Polite."));
    assert_eq!(c.sides[0].told, ["I failed."]);
    assert!(c.sides[0].heard.is_empty());
    assert_eq!(
        c.sides[1].heard,
        [Heard {
            from: "kite".into(),
            about: 41,
            text: "Lost it.".into()
        }]
    );
    assert!(c.sides.iter().all(|side| side.matters.is_empty()));
    push(&s, &mut l, &b);
    let brief = crate::life::known::brief(&s, &l, "reed").to_string();
    assert!(brief.contains("Lost it.") && !brief.contains("Polite."));
}

#[test]
fn how_one_spoke_is_kept_only_when_it_quotes_nobody() {
    let mut s = setting();
    s.rules.turns = 3;
    let mut l = start(&s);
    speak(&s, &mut l, say("The boat left the pier before six."));
    speak(&s, &mut l, say("Really?"));
    speak(&s, &mut l, say("네"));
    let kept = |note: &str| {
        let mut one = side("Fine.");
        one["spoke"] = json!(note);
        let b = script(&s, &l, &[json!({"what":"They spoke."}), one, side("Fine.")]).unwrap();
        let Body::Close(c) = b else { panic!() };
        c.sides[0].spoke.is_some()
    };
    assert!(kept("Plain and friendly, by first name."));
    assert!(!kept("The boat left the pier before six."));
    assert!(!kept("Said the boat left the pier before six, politely."));
    assert!(!kept("Really?"));
    assert!(!kept("I whispered “Really?” to Reed."));
    assert!(!kept("“네” 하고 짧게 답했다."));
    assert!(kept("네가 먼저 놓아서 편하게 말했다."));
}

#[test]
fn every_schema_object_is_closed_and_requires_all_fields() {
    fn check(node: &Value) {
        match node {
            Value::Object(m) => {
                if node["type"] == "object" || m.contains_key("properties") {
                    assert_eq!(node["additionalProperties"], false);
                    let mut keys: Vec<_> = node["properties"].as_object().unwrap().keys().collect();
                    keys.sort();
                    let mut required: Vec<String> =
                        serde_json::from_value(node["required"].clone()).unwrap();
                    required.sort();
                    assert_eq!(required, keys.into_iter().cloned().collect::<Vec<_>>());
                }
                m.values().for_each(check);
            }
            Value::Array(a) => a.iter().for_each(check),
            _ => {}
        }
    }
    let mut s = setting();
    s.rules.turns = 1;
    let mut l = start(&s);
    let chat = fold(
        &s,
        &[("tick".into(), AT, tick(vec![encounter(Meaning::Everyday)]))],
    );
    let verify = |l: &Life| {
        for run in ask(&s, l, &due(&s, l).unwrap(), &minds()).unwrap().iter() {
            let schema: Value = serde_json::from_str(&run.shape.schema.0).unwrap();
            assert_eq!(schema["type"], "object");
            check(&schema);
        }
    };
    verify(&chat);
    verify(&l);
    speak(&s, &mut l, say("Hi."));
    verify(&l);
}

#[test]
fn strangers_are_not_given_a_name_and_each_turn_knows_how_many_remain() {
    let mut s = setting();
    s.rules.turns = 2;
    let ties = std::mem::take(&mut s.ties);
    for (why, met) in [(Meaning::First, false), (Meaning::Sought, true)] {
        if met {
            s.ties.clone_from(&ties);
        }
        let e = encounter(why);
        let o = open(&s, &Life::default(), AT, &e, &[]);
        let mut l = fold(
            &s,
            &[
                ("tick".into(), AT, tick(vec![e])),
                ("open".into(), AT, Body::Open(o)),
            ],
        );
        let mut numbers = String::new();
        for left in [2, 1] {
            let step = due(&s, &l).unwrap();
            let runs = ask(&s, &l, &step, &minds()).unwrap();
            let input: Value = serde_json::from_str(&runs.first.input).unwrap();
            assert_eq!(input["turns_left"], left);
            assert_eq!(input["scene"]["at"], "2026-03-02 Monday 12:00");
            numbers.push_str(&input["scene"].to_string());
            for person in input["scene"]["people"].as_array().unwrap() {
                let own = person["id"] == input["you"];
                assert_eq!(person["name"].is_string(), own || met);
            }
            speak(&s, &mut l, say("Hello."));
        }
        assert!(!numbers.contains(&AT.to_string()));
    }
}

#[test]
fn an_unsettled_matter_is_a_reason_only_for_the_one_who_holds_it() {
    let mut s = setting();
    s.rules.turns = 2;
    let e = encounter(Meaning::Unsettled);
    let o = open(&s, &Life::default(), AT, &e, &[]);
    let mut l = fold(
        &s,
        &[
            ("tick".into(), AT, tick(vec![e])),
            ("open".into(), AT, Body::Open(o)),
        ],
    );
    let mut reasons = std::collections::BTreeMap::new();
    for _ in 0..2 {
        let step = due(&s, &l).unwrap();
        let Due::Turn { agent, .. } = &step else {
            panic!()
        };
        let runs = ask(&s, &l, &step, &minds()).unwrap();
        let input: Value = serde_json::from_str(&runs.first.input).unwrap();
        reasons.insert(agent.clone(), input["reason"].clone());
        speak(&s, &mut l, say("Hello."));
    }
    // Reed holds the matter. Kite has not been told that anything is wrong.
    assert_eq!(reasons["reed"], "unsettled");
    assert_ne!(reasons["kite"], "unsettled");
}

#[test]
fn neither_the_side_request_nor_the_proposal_carries_a_relationship_verdict() {
    let mut s = setting();
    s.rules.turns = 1;
    let mut l = start(&s);
    speak(&s, &mut l, say("Welcome back."));
    let mut note = side("Formal.");
    note["felt"] = json!("Private hope.");
    note["shifts"] =
        json!([{"toward":"reed","way":"closer","because":["this"],"note":"Private inference."}]);
    let body = script(
        &s,
        &l,
        &[
            json!({"what":"They greeted each other."}),
            note,
            side("Plain."),
        ],
    )
    .unwrap();
    let serialized = serde_json::to_string(&body).unwrap();
    assert!(!serialized.contains("Private"));
    let runs = ask(&s, &l, &due(&s, &l).unwrap(), &minds()).unwrap();
    for run in runs.iter() {
        let shape: Value = serde_json::from_str(&run.shape.schema.0).unwrap();
        for key in ["felt", "shifts"] {
            assert!(shape["properties"].get(key).is_none());
        }
    }
}

#[test]
fn a_secret_cannot_come_out_at_a_first_meeting_even_in_a_quarrel() {
    const SECRET: &str = "Reed forged the tide records for a whole winter.";
    let mut s = setting();
    s.rules.turns = 4;
    let reed = s.cast.iter_mut().find(|p| p.id == "reed").unwrap();
    reed.secrets = vec![SECRET.into()];
    reed.knows = vec!["Has never told anyone about the lost skiff.".into()];
    // Kite holds a grudge about it. The two know each other, but have never talked here.
    for tie in &mut s.ties {
        tie.unsettled = (tie.from == "kite").then(|| "Doubts the numbers for January.".into());
    }
    let mut e = encounter(Meaning::Unsettled);
    e.sought_by = Some("kite".into());
    let o = open(&s, &Life::default(), AT, &e, &[]);
    let steps = [
        ("tick".into(), AT, tick(vec![e])),
        ("open".into(), AT, Body::Open(o)),
    ];
    let mut l = fold(&s, &steps);
    let request = |l: &Life| {
        let run = *ask(&s, l, &due(&s, l).unwrap(), &minds()).unwrap().first;
        let input: Value = serde_json::from_str(&run.input).unwrap();
        (format!("{} {}", run.instructions, run.input), input)
    };
    let (all, input) = request(&l);
    assert_eq!(input["you"], "kite");
    // Kite hides nothing, so nothing tells them to be on their guard.
    for field in ["held_back", "secrets", "only_you_know"] {
        assert!(input.get(field).is_none(), "{field}");
    }
    assert!(!all.contains("dodge, deny, lie") && all.contains("speak of it freely"));
    assert!(!all.contains(SECRET) && !all.contains("lost skiff"));
    speak(&s, &mut l, say("You made those numbers up, admit it!"));

    let (all, input) = request(&l);
    assert_eq!(input["you"], "reed");
    // They know that they hide something, and the page cannot give it away.
    assert_eq!(input["held_back"], 1);
    assert!(!all.contains(SECRET) && input.get("secrets").is_none());
    assert_eq!(
        input["only_you_know"],
        json!(["Has never told anyone about the lost skiff."])
    );
    assert!(all.contains("a quarrel, or a first meeting is no reason to confess"));
    assert!(all.contains("dodge, deny, lie") && !all.contains("speak of it freely"));

    // Known from a memory or a plan, it is still refused, whether said, shown or offered.
    let confession = "Fine. I forged the tide records for a whole winter.";
    let broken = "Fine. I forged\nthe tide records\nfor a whole winter.";
    let mut shown = say("Fine.");
    shown["does"] = json!("Writes: forged the tide records for a whole winter.");
    let mut offered = say("Fine.");
    offered["offer"] = json!({"plan":null,"aim":confession,"next":null,"over":false});
    for turn in [say(confession), say(broken), shown, offered] {
        assert!(script(&s, &l, &[turn]).is_err());
    }
    // Repeating the accusation or dodging it gives nothing away.
    assert!(script(&s, &l, &[say("I made those numbers up? Nonsense.")]).is_ok());
    speak(&s, &mut l, say("Mind your own charts."));
    speak(&s, &mut l, say("Fine, keep it."));
    speak(&s, &mut l, say("I will."));

    // Neither the shared account nor the other's own ever saw it.
    let runs = ask(&s, &l, &due(&s, &l).unwrap(), &minds()).unwrap();
    for run in runs.iter() {
        assert!(!format!("{} {}", run.instructions, run.input).contains(SECRET));
    }
    let account = json!({"what":"Kite accused Reed, who sent Kite away."});
    let b = script(&s, &l, &[account, side("Curt."), side("Curt.")]).unwrap();
    push(&s, &mut l, &b);

    // Once they have talked, it is Reed's to keep or to tell.
    let later = AT + 24 * HOUR;
    let mut e = encounter(Meaning::Sought);
    e.sought_by = Some("reed".into());
    let next = Body::Tick(Tick {
        at: later,
        verdicts: vec![],
        sights: vec![],
        encounters: vec![e.clone()],
    });
    l.apply(&s, &record(l.seq + 1, "tick/later", later, &next))
        .unwrap();
    let o = Body::Open(open(&s, &l, later, &e, &[]));
    let key = due(&s, &l).unwrap().key();
    l.apply(&s, &record(l.seq + 1, &key, later, &o)).unwrap();
    let (all, input) = request(&l);
    assert_eq!(input["you"], "reed");
    assert_eq!(input["secrets"], json!([SECRET]));
    assert!(input.get("held_back").is_none() && all.contains("dodge, deny, lie"));
    assert!(script(&s, &l, &[say(confession)]).is_ok());
}

#[test]
fn an_ordinary_fact_is_not_kept_back_only_because_the_other_does_not_know_it() {
    const SECRET: &str = "Reed forged the tide records for a whole winter.";
    const ORDINARY: [&str; 2] = [
        "Fern and Moss are friends of Reed's.",
        "The secretary at the harbour office lends out lamps.",
    ];
    const KEPT: [&str; 3] = [
        "Has never told anyone about the lost skiff.",
        "Moss told Reed about the loan in confidence.",
        "Once forged the tide records for the harbour.",
    ];
    let mut s = setting();
    let reed = s.cast.iter_mut().find(|p| p.id == "reed").unwrap();
    reed.secrets = vec![SECRET.into()];
    reed.knows = ORDINARY
        .iter()
        .chain(&KEPT)
        .map(|k| k.to_string())
        .collect();
    let mut l = start(&s);
    speak(&s, &mut l, say("Who could lend me a lamp?"));
    let request = |l: &Life| {
        let run = *ask(&s, l, &due(&s, l).unwrap(), &minds()).unwrap().first;
        let input: Value = serde_json::from_str(&run.input).unwrap();
        (run.instructions, input)
    };
    let (told, input) = request(&l);
    assert_eq!(input["you"], "reed");
    // What everyone may hear stands only with what they know. The rest is marked as theirs.
    assert_eq!(
        input["brief"]["always"],
        json!(s.person("reed").unwrap().knows)
    );
    assert_eq!(input["only_you_know"], json!(KEPT));
    for part in [
        "The rest of brief is ordinary, even when they do not know it yet",
        "stays unsaid if it is untold, hidden, shameful or was told to you in confidence",
        "dodge, deny, lie",
    ] {
        assert!(told.contains(part), "{part}");
    }
    // The secret is as closed as before, and the ordinary fact can be said.
    assert_eq!(input["held_back"], 1);
    assert!(input.get("secrets").is_none() && !input.to_string().contains(SECRET));
    assert!(
        script(
            &s,
            &l,
            &[say("The secretary at the harbour office lends out lamps.")]
        )
        .is_ok()
    );
    assert!(
        script(
            &s,
            &l,
            &[say("I forged the tide records for a whole winter.")]
        )
        .is_err()
    );

    // Having talked before changes what they hold of the secret, not what is ordinary.
    let both = [("kite", "reed"), ("reed", "kite")];
    l.met.extend(both.map(|(a, b)| (a.into(), b.into())));
    let (_, input) = request(&l);
    assert_eq!(input["secrets"], json!([SECRET]));
    assert_eq!(input["only_you_know"], json!(KEPT));
}

#[test]
fn a_want_is_for_its_owner_to_say_and_never_carries_a_secret() {
    const SECRET: &str = "Reed forged the tide records for a whole winter.";
    const WANT: &str = "Needs a dry place to sleep, since the roof fell in.";
    const LEAK: &str = "Wants help hiding that Reed forged the tide records.";
    let mut s = setting();
    let reed = s.cast.iter_mut().find(|p| p.id == "reed").unwrap();
    reed.wants = vec![WANT.into(), LEAK.into()];
    reed.secrets = vec![SECRET.into()];
    let mut l = start(&s);
    let request = |l: &Life| {
        let run = *ask(&s, l, &due(&s, l).unwrap(), &minds()).unwrap().first;
        let input: Value = serde_json::from_str(&run.input).unwrap();
        (run.input, input)
    };
    // The other never sees it, and who wants nothing in particular gets no such field.
    let (all, input) = request(&l);
    assert_eq!(input["you"], "kite");
    assert!(!all.contains("dry place") && input.get("wants").is_none());
    speak(&s, &mut l, say("You look soaked."));

    let (all, input) = request(&l);
    assert_eq!(input["you"], "reed");
    assert_eq!(input["wants"], json!([WANT]));
    // It stands apart from what they hide, and the one that repeats a secret is gone.
    assert!(!input["only_you_know"].to_string().contains("dry place"));
    assert_eq!(input["held_back"], 1);
    assert!(!all.contains("forged") && input.get("secrets").is_none());
    // Reed may say it outright, but what is hidden behind it is still refused.
    let open = "I need a dry place to sleep, since the roof fell in.";
    assert!(script(&s, &l, &[say(open)]).is_ok());
    assert!(script(&s, &l, &[say("Reed forged the tide records.")]).is_err());

    // A secret of a single word is found too, here also in Korean ("is pregnant"),
    // and an empty one takes nothing away.
    let mut short = s.clone();
    let reed = short.cast.iter_mut().find(|p| p.id == "reed").unwrap();
    reed.secrets = vec![
        "\u{c784}\u{c2e0}\u{d588}\u{b2e4}".into(),
        "Bankrupt.".into(),
        String::new(),
    ];
    let kept = "Hopes for work at the bank.";
    reed.wants = [
        "\u{c784}\u{c2e0}\u{d588}\u{b2e4}",
        "\u{c784}\u{c2e0}\u{d588}\u{b2e4}\u{ace0} \u{b9d0}\u{d558}\u{ae30}",
        "A loan, being BANKRUPT",
        kept,
    ]
    .map(String::from)
    .into();
    let run = *ask(&short, &l, &due(&short, &l).unwrap(), &minds())
        .unwrap()
        .first;
    let input: Value = serde_json::from_str(&run.input).unwrap();
    assert_eq!(input["wants"], json!([kept]));

    // Once they have talked, the secret itself is shown and so is the want.
    let both = [("kite", "reed"), ("reed", "kite")];
    l.met.extend(both.map(|(a, b)| (a.into(), b.into())));
    let (_, input) = request(&l);
    assert_eq!(input["wants"], json!([WANT, LEAK]));
    assert_eq!(input["secrets"], json!([SECRET]));
}

#[test]
fn a_reason_the_want_keeps_private_is_not_volunteered() {
    const SECRET: &str = "Reed forged the tide records for a whole winter.";
    // Nothing else marks these reasons as hidden, only the want itself.
    const WANTS: [&str; 2] = [
        "Wants Kite to take the night watch. The reason, a bad cough, is to stay private.",
        "Hopes to borrow the skiff, without saying it is for the doctor so Kite will not worry.",
    ];
    let mut s = setting();
    for guarded in [false, true] {
        let reed = s.cast.iter_mut().find(|p| p.id == "reed").unwrap();
        reed.wants = WANTS.map(String::from).into();
        reed.secrets = guarded.then(|| SECRET.into()).into_iter().collect();
        let mut l = start(&s);
        speak(&s, &mut l, say("You look tired."));
        let run = *ask(&s, &l, &due(&s, &l).unwrap(), &minds()).unwrap().first;
        let input: Value = serde_json::from_str(&run.input).unwrap();
        assert_eq!(input["you"], "reed");
        // The want stays whole, so they know what to go after and what to leave unsaid.
        assert_eq!(input["wants"], json!(WANTS));
        let told = |part: &str| run.instructions.contains(part);
        for part in [
            "tell them why it matters to you and how things stand with you, unless",
            "is to stay private or unsaid, for instance so as not to worry them",
            "never tell or hint at that reason, even when asked, and still go after the want itself",
        ] {
            assert!(told(part), "{part}");
        }
        // What follows does not take it back, with secrets or without.
        assert_eq!(told("except a reason that wants keeps private"), guarded);
        assert_eq!(
            told("in confidence, and a reason that wants keeps private, stays unsaid"),
            !guarded
        );
        // The guard on secrets at a first meeting is as it was.
        assert_eq!(told("a first meeting is no reason to confess"), guarded);
        assert_eq!(input.get("held_back"), guarded.then_some(&json!(1)));
        assert!(!run.input.contains(SECRET) && input.get("secrets").is_none());
        // Without the reason, the want can still be said outright.
        let bare = say("Would you take the night watch? And could I have the skiff tomorrow?");
        assert!(script(&s, &l, &[bare]).is_ok());
    }
}

#[test]
fn an_account_that_stops_midway_is_asked_for_again_and_never_recorded() {
    let mut s = setting();
    s.rules.turns = 1;
    let mut l = start(&s);
    speak(&s, &mut l, say("Is this yours?"));
    let close = |what: &str| {
        script(
            &s,
            &l,
            &[json!({"what":what}), side("Fine."), side("Fine.")],
        )
    };
    assert!(close("Kite waved Reed over and asked why Reed... ").is_err());
    assert!(close("Kite waved Reed over and").is_err());
    assert!(close("S.").is_err());
    assert!(close("Kite asked, \"Is this yours?\"").is_ok());
    // After the last try the meeting stands without an account.
    assert_eq!(finish(&s, &l).what, None);

    let chat = fold(
        &s,
        &[("tick".into(), AT, tick(vec![encounter(Meaning::Everyday)]))],
    );
    assert!(script(&s, &chat, &[json!({"what":"They waved and"})]).is_err());
    assert!(script(&s, &chat, &[json!({"what":"K. \u{a0}"})]).is_err());
}
