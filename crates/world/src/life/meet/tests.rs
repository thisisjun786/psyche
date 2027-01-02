// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::life::support::*;
use psys_outlets::Json;
use serde_json::{Value, json};

#[path = "crowd.rs"]
mod crowd;
#[path = "privacy.rs"]
mod privacy;

const AT: Ms = MIDNIGHT + 12 * HOUR;

fn encounter(why: Meaning) -> Encounter {
    Encounter {
        place: "pier".into(),
        agents: ["kite".into(), "reed".into()],
        why,
        sought_by: None,
        joined: vec![],
    }
}

fn tick(encounters: Vec<Encounter>) -> Body {
    Body::Tick(Tick {
        at: AT,
        verdicts: vec![],
        sights: vec![],
        encounters,
    })
}

fn start(s: &Setting) -> Life {
    let mut e = encounter(Meaning::First);
    e.sought_by = Some("kite".into());
    let o = open(s, &Life::default(), AT, &e, &[]);
    fold(
        s,
        &[
            ("tick".into(), AT, tick(vec![e])),
            ("open".into(), AT, Body::Open(o)),
        ],
    )
}

fn script(s: &Setting, l: &Life, values: &[Value]) -> Result<Body, WorkerError> {
    let step = due(s, l).unwrap();
    let runs = ask(s, l, &step, &minds())?;
    let raw: Vec<_> = values
        .iter()
        .map(|v| Json(format!("```json\n{v}\n```")))
        .collect();
    assert_eq!(runs.iter().count(), raw.len());
    let asked: Vec<_> = runs
        .iter()
        .zip(&raw)
        .map(|(run, answer)| Asked { run, answer })
        .collect();
    read(s, l, &step, &asked)
}

fn push(s: &Setting, l: &mut Life, b: &Body) {
    let key = due(s, l).unwrap().key();
    l.apply(s, &record(l.seq + 1, &key, AT, b)).unwrap();
}

fn say(line: &str) -> Value {
    json!({"say":line,"does":null,"offer":null,"answer":null,"mentions":[],"leaves":false})
}

fn speak(s: &Setting, l: &mut Life, v: Value) -> Words {
    let b = script(s, l, &[v]).unwrap();
    push(s, l, &b);
    let Body::Turn(t) = b else { panic!() };
    t.words.unwrap()
}

fn finish(s: &Setting, l: &Life) -> Close {
    let Body::Close(c) = give_up(s, l, &due(s, l).unwrap()) else {
        panic!()
    };
    c
}

#[test]
fn busy_open_consumes_only_its_encounter() {
    let s = setting();
    let e = encounter(Meaning::Sought);
    let mut next = encounter(Meaning::Everyday);
    next.agents = ["fern".into(), "moss".into()];
    let mut l = fold(
        &s,
        &[("tick".into(), AT, tick(vec![e.clone(), next.clone()]))],
    );
    assert!(ask(&s, &l, &due(&s, &l).unwrap(), &minds()).is_err());
    let o = open(&s, &l, AT, &e, &["reed".into()]);
    assert!(!o.held);
    push(&s, &mut l, &Body::Open(o));
    assert_eq!(
        due(&s, &l),
        Some(Due::Chat {
            at: AT,
            encounter: next
        })
    );
}

#[test]
fn a_finished_activity_is_no_longer_what_someone_is_doing() {
    let s = setting();
    let mut l = fold(
        &s,
        &[("tick".into(), AT, tick(vec![encounter(Meaning::Everyday)]))],
    );
    for (id, busy_until) in [("kite", AT), ("reed", AT + MINUTE)] {
        let stay = Stay {
            place: "pier".into(),
            what: Some("Look for the book.".into()),
            from: AT - HOUR,
            busy_until,
            talk_until: AT - HOUR,
            back_at: 0,
            heading: None,
            plan: None,
        };
        l.stays.insert(id.into(), stay);
    }
    let runs = ask(&s, &l, &due(&s, &l).unwrap(), &minds()).unwrap();
    let input: Value = serde_json::from_str(&runs.iter().next().unwrap().input).unwrap();
    assert_eq!(input["people"][0]["doing"], Value::Null);
    assert_eq!(input["people"][1]["doing"], "Look for the book.");
    assert_eq!(input["sought_by"], Value::Null);
    l.waiting[0].1.sought_by = Some("reed".into());
    let runs = ask(&s, &l, &due(&s, &l).unwrap(), &minds()).unwrap();
    let input: Value = serde_json::from_str(&runs.first.input).unwrap();
    assert_eq!(input["sought_by"], "reed");
}

#[test]
fn a_light_exchange_goes_on_from_what_both_went_through() {
    let s = setting();
    let mut l = fold(
        &s,
        &[("tick".into(), AT, tick(vec![encounter(Meaning::Everyday)]))],
    );
    let known = |seq, minutes, what: &str| Known {
        seq,
        event: seq,
        how: How::TookPart,
        occurred: AT - minutes * MINUTE,
        learned: AT - minutes * MINUTE,
        place: None,
        with: vec!["kite".into(), "reed".into()],
        what: what.into(),
    };
    let shared = [
        known(11, 30, "Old."),
        known(12, 20, "Kite apologized."),
        known(13, 10, "They shook hands."),
    ];
    // The same words at the same minute, but in two places.
    let apart = Known {
        with: vec![],
        ..known(17, 3, "Swept the floor.")
    };
    l.known.insert(
        "kite".into(),
        [
            &shared[..],
            &[
                known(14, 5, "Kite sulked."),
                known(16, 4, "Kite came to pry."),
                apart.clone(),
            ],
        ]
        .concat(),
    );
    l.known.insert(
        "reed".into(),
        [
            &shared[..],
            &[
                known(15, 5, "Reed sighed."),
                known(16, 4, "Reed came to hide."),
                apart,
            ],
        ]
        .concat(),
    );
    let runs = ask(&s, &l, &due(&s, &l).unwrap(), &minds()).unwrap();
    let input: Value = serde_json::from_str(&runs.first.input).unwrap();
    let told: Vec<_> = input["earlier"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| &e["what"])
        .collect();
    assert_eq!(told, ["Kite apologized.", "They shook hands."]);
    for private in [
        "Kite sulked.",
        "Reed sighed.",
        "Kite came to pry.",
        "Reed came to hide.",
        "Swept the floor.",
    ] {
        assert!(!runs.first.input.contains(private));
    }
}

#[test]
fn only_a_shared_plan_makes_two_people_do_something_together() {
    let s = setting();
    let together = |plans: [Option<&str>; 2]| {
        let went = |(agent, plan): (&str, Option<&str>)| Verdict {
            agent: agent.into(),
            attempt: Attempt {
                at: AT,
                until: AT + HOUR,
                place: "pier".into(),
                what: "Reads the gauge.".into(),
                with: vec![],
                plan: plan.map(Into::into),
            },
            result: Outcome::Went,
            missed: vec![],
        };
        let mut both = tick(vec![encounter(Meaning::Everyday)]);
        if let Body::Tick(t) = &mut both {
            t.verdicts = ["kite", "reed"].into_iter().zip(plans).map(went).collect();
        }
        let l = fold(&s, &[("tick".into(), AT, both)]);
        let runs = ask(&s, &l, &due(&s, &l).unwrap(), &minds()).unwrap();
        let input: Value = serde_json::from_str(&runs.first.input).unwrap();
        assert_eq!(input["people"][0]["doing"], input["people"][1]["doing"]);
        input["together"].clone()
    };
    assert_eq!(together([Some("promise#0"), Some("promise#0")]), true);
    assert_eq!(together([Some("promise#0"), Some("promise#1")]), false);
    assert_eq!(together([Some("promise#0"), None]), false);
    assert_eq!(together([None, None]), false);
}

#[test]
fn a_step_set_for_the_middle_of_a_talk_starts_when_it_is_over() {
    let mut s = setting();
    s.rules.turns = 4;
    for (minutes, starts) in [(1, 2), (2, 2), (3, 3)] {
        let mut l = start(&s);
        speak(&s, &mut l, offer(AT + minutes * MINUTE, "pier"));
        speak(&s, &mut l, answer(1, true));
        speak(&s, &mut l, say("Ready."));
        speak(&s, &mut l, say("Coming."));
        let c = finish(&s, &l);
        assert_eq!(c.until, AT + 2 * MINUTE);
        let next = c.agreed[0].next.as_ref().unwrap();
        assert_eq!(next.at, AT + starts * MINUTE);
    }
    // Twenty minutes away, "right now" is when they can be there.
    let mut l = start(&s);
    speak(&s, &mut l, offer(AT + MINUTE, "cafe"));
    speak(&s, &mut l, answer(1, true));
    speak(&s, &mut l, say("Ready."));
    speak(&s, &mut l, say("Coming."));
    let next = finish(&s, &l).agreed[0].next.clone().unwrap();
    assert_eq!(next.at, AT + 22 * MINUTE);
}

#[test]
fn everyone_is_told_the_time_that_is_kept() {
    let mut s = setting();
    s.rules.turns = 4;
    let mut l = start(&s);
    speak(&s, &mut l, offer(AT + MINUTE, "cafe"));
    speak(&s, &mut l, answer(1, true));
    speak(&s, &mut l, say("Ready."));
    speak(&s, &mut l, say("Coming."));
    let kept = finish(&s, &l).agreed[0].next.clone().unwrap();
    let runs = ask(&s, &l, &due(&s, &l).unwrap(), &minds()).unwrap();
    assert_eq!(runs.iter().count(), 3);
    for run in runs.iter() {
        let input: Value = serde_json::from_str(&run.input).unwrap();
        let scene = if input["scene"].is_null() {
            &input
        } else {
            &input["scene"]
        };
        assert_eq!(scene["agreed"][0]["next"]["at"], s.stamp(kept.at));
    }
}

#[test]
fn a_name_is_hidden_only_from_who_has_not_heard_it() {
    let mut s = setting();
    s.ties.clear();
    let mut l = start(&s);
    let name = |l: &Life, reader: usize| {
        let run = ask(&s, l, &due(&s, l).unwrap(), &minds()).unwrap().first;
        let input: Value = serde_json::from_str(&run.input).unwrap();
        assert_eq!(input["you"], ["kite", "reed"][reader]);
        input["scene"]["people"][1 - reader]["name"].clone()
    };
    assert_eq!(name(&l, 0), Value::Null);
    l.met.insert(("reed".into(), "kite".into()));
    assert_eq!(name(&l, 0), Value::Null);
    l.met.insert(("kite".into(), "reed".into()));
    assert_eq!(name(&l, 0), "reed");
}

#[test]
fn what_both_keep_names_only_who_the_other_can_name() {
    let mut s = setting();
    s.rules.turns = 2;
    let ties = std::mem::take(&mut s.ties);
    let names = |s: &Setting, l: &Life, step: &Due| {
        let run = ask(s, l, step, &minds()).unwrap().first;
        let input: Value = serde_json::from_str(&run.input).unwrap();
        [0, 1].map(|i| input["people"][i]["name"].clone())
    };
    let mut l = start(&s);
    speak(&s, &mut l, say("Hello."));
    let mut nod = say("");
    nod["does"] = json!("nods");
    speak(&s, &mut l, nod);
    assert_eq!(
        names(&s, &l, &due(&s, &l).unwrap()),
        [json!("kite"), Value::Null]
    );

    let chat = Due::Chat {
        at: AT,
        encounter: encounter(Meaning::Everyday),
    };
    let mut l = fold(
        &s,
        &[("tick".into(), AT, tick(vec![encounter(Meaning::Everyday)]))],
    );
    assert_eq!(names(&s, &l, &chat), [Value::Null, Value::Null]);
    let mut told = s.clone();
    let kite = told.cast.iter_mut().find(|p| p.id == "kite").unwrap();
    kite.name = "Maribel".into();
    let named = minds().with("kite", |voice| {
        voice.perspective = "Maribel draws maps.".into();
        voice.tone = "Maribel hums.".into();
    });
    let input = ask(&told, &l, &chat, &named).unwrap().first.input;
    assert!(input.contains("draws maps.") && !input.contains("Maribel"));
    // A passing exchange tells no names, whatever is written of it.
    let b = script(&s, &l, &[json!({"what":"They waved."})]).unwrap();
    push(&s, &mut l, &b);
    assert!(l.met.is_empty() && !l.chatted.is_empty());
    s.ties = ties;
    let l = fold(
        &s,
        &[("tick".into(), AT, tick(vec![encounter(Meaning::Everyday)]))],
    );
    assert_eq!(names(&s, &l, &chat), [json!("kite"), json!("reed")]);
}

#[test]
fn each_goes_on_speaking_to_the_other_as_they_last_did() {
    let mut s = setting();
    s.rules.turns = 2;
    let mut l = start(&s);
    speak(&s, &mut l, say("One."));
    speak(&s, &mut l, say("Two."));
    let mut c = finish(&s, &l);
    c.sides = ["kite", "reed"]
        .map(|id| Side {
            agent: id.into(),
            spoke: (id == "kite").then(|| "Polite.".into()),
            took: None,
            told: vec![],
            heard: vec![],
            matters: vec![],
        })
        .into();
    push(&s, &mut l, &Body::Close(c));
    // The end is told outside, and the records say nothing about it any more.
    let ended = l.ended.clone().unwrap();
    assert_eq!(ended.record, l.seq);
    assert_eq!(ended.spoke, [("kite".into(), "Polite.".into())]);
    let bare = crate::life::bond::toward(&s, &l, &minds(), "kite", "reed");
    assert_eq!(bare["spoke"], Value::Null);
    let minds = minds().with("kite", |voice| {
        voice.toward.get_mut("reed").unwrap().spoke = Some("Polite.".into());
    });
    let meets = |why| {
        let later = Body::Tick(Tick {
            at: AT + HOUR,
            verdicts: vec![],
            sights: vec![],
            encounters: vec![encounter(why)],
        });
        let mut l = l.clone();
        let later = record(l.seq + 1, "tick/2", AT + HOUR, &later);
        l.apply(&s, &later).unwrap();
        l
    };
    // Both heard it, so in passing they speak to each other the same way.
    let mut passing = meets(Meaning::Everyday);
    let sheets = |s: &Setting, l: &Life| {
        let run = ask(s, l, &due(s, l).unwrap(), &minds).unwrap().first;
        let input: Value = serde_json::from_str(&run.input).unwrap();
        [0, 1].map(|i| input["sheets"][i]["spoke"].clone())
    };
    assert_eq!(sheets(&s, &passing), [json!("Polite."), Value::Null]);
    // It may hold either name, so it is given only while both know the other's.
    let mut strangers = s.clone();
    strangers.ties.clear();
    passing.known.clear();
    for (heard, given) in [
        (vec![], false),
        (vec![("kite", "reed")], false),
        (vec![("reed", "kite")], false),
        (vec![("kite", "reed"), ("reed", "kite")], true),
    ] {
        let heard = heard.into_iter().map(|(a, b)| (a.into(), b.into()));
        passing.met = heard.collect();
        let first = sheets(&strangers, &passing)[0].clone();
        assert_eq!(first == "Polite.", given);
        assert_eq!(first.is_null(), !given);
    }
    // In a talk nobody is asked with it but the one who spoke that way.
    let mut talk = meets(Meaning::Sought);
    let held = open(&s, &talk, AT + HOUR, &encounter(Meaning::Sought), &[]);
    push(&s, &mut talk, &Body::Open(held));
    for asked in [1, 1, 3] {
        let runs = ask(&s, &talk, &due(&s, &talk).unwrap(), &minds).unwrap();
        assert_eq!(runs.iter().count(), asked);
        for run in runs.iter() {
            let input: Value = serde_json::from_str(&run.input).unwrap();
            assert_eq!(run.input.contains("Polite."), input["you"] == "kite");
        }
        if asked == 1 {
            speak(&s, &mut talk, say("Again."));
        }
    }
    // Records from before this field still read, and so do those that had another name for it.
    let named: Side = serde_json::from_value(
        json!({"agent":"kite","manner":"Polite.","told":[],"heard":[],"matters":[]}),
    )
    .unwrap();
    assert_eq!(named.spoke.as_deref(), Some("Polite."));
    let old = json!({"agent":"kite","felt":"Fine.","told":[],"heard":[],"shifts":[],"matters":[]});
    assert_eq!(serde_json::from_value::<Side>(old).unwrap().spoke, None);
}

#[test]
fn a_time_at_which_one_of_them_sleeps_is_no_time() {
    let mut s = setting();
    s.rules.turns = 2;
    let mut l = start(&s);
    // Reed goes to bed at 23:30 and Kite later.
    for (time, dated) in [
        (at(0, 23, 29), true),
        (at(0, 23, 30), false),
        (at(1, 5, 44), false),
        (at(1, 5, 45), true),
    ] {
        let mut l = l.clone();
        speak(&s, &mut l, offer(time, "pier"));
        speak(&s, &mut l, answer(1, true));
        let c = finish(&s, &l);
        assert_eq!(c.agreed.len(), 1);
        assert_eq!(c.agreed[0].next.is_some(), dated, "{}", s.stamp(time));
    }
    // A plan that had a date keeps it.
    let old = Next {
        at: at(0, 15, 0),
        place: "pier".into(),
        what: "Reads the gauge.".into(),
    };
    l.plans.insert("old".into(), l.plans["seed#0"].clone());
    let plan = l.plans.get_mut("old").unwrap();
    plan.agents = vec!["kite".into(), "reed".into()];
    plan.next = Some(old.clone());
    let mut late = offer(at(0, 23, 45), "pier");
    late["offer"]["plan"] = json!("old");
    speak(&s, &mut l, late);
    speak(&s, &mut l, answer(1, true));
    let c = finish(&s, &l);
    assert!(c.agreed.is_empty());
    push(&s, &mut l, &Body::Close(c));
    assert_eq!(l.plans["old"].next, Some(old));
}

#[test]
fn a_talk_that_puts_off_sleep_can_cost_the_next_morning() {
    let mut s = setting();
    // Both go to bed a minute after noon. Not one minute less of sleep will do until 4:30.
    let bed = AT + MINUTE;
    for person in &mut s.cast {
        (person.wakes, person.sleeps) = (270, 721);
    }
    s.rules.min_sleep_ms = at(1, 4, 30) - bed;
    for (turns, dated) in [(2, true), (4, false)] {
        s.rules.turns = turns;
        let mut l = start(&s);
        let day = DayState {
            day: 0,
            awake: true,
            until: bed,
            tries: vec![],
        };
        l.days.insert("kite".into(), day.clone());
        l.days.insert("reed".into(), day);
        // A quarter of an hour on foot after waking.
        speak(&s, &mut l, offer(at(1, 4, 45), "pier"));
        speak(&s, &mut l, answer(1, true));
        for _ in 2..turns {
            speak(&s, &mut l, say("One more thing."));
        }
        let c = finish(&s, &l);
        assert_eq!(
            c.agreed[0].next.is_some(),
            dated,
            "ends {}",
            s.stamp(c.until)
        );
    }
}

#[test]
fn a_line_taken_back_leaves_what_the_two_agreed_on_after_it() {
    let mut s = setting();
    s.rules.turns = 4;
    let mut l = start(&s);
    let mut left = l.clone();
    speak(&s, &mut l, say("Morning."));
    speak(&s, &mut l, offer(at(0, 15, 0), "pier"));
    speak(&s, &mut l, answer(2, true));
    let turns = l.meeting.as_ref().unwrap().turns.clone();
    for t in &turns[1..] {
        push(&s, &mut left, &Body::Turn(t.clone()));
    }
    assert_eq!(left.meeting.as_ref().unwrap().turns, turns[1..]);
    // The next line keeps its own number, and the talk is as long as it was.
    let next = |l: &Life| due(&s, l);
    assert_eq!(next(&left), next(&l));
    speak(&s, &mut l, say("See you."));
    speak(&s, &mut left, say("See you."));
    let (whole, rest) = (finish(&s, &l), finish(&s, &left));
    assert_eq!(rest.agreed.len(), 1);
    assert_eq!(
        (rest.agreed, rest.until, rest.ending),
        (whole.agreed, whole.until, whole.ending)
    );
}

#[test]
fn of_two_dates_for_one_aim_only_the_one_taken_back_goes() {
    let mut s = setting();
    s.rules.turns = 4;
    // Whoever names an hour that is over has agreed on something without a time.
    for hours in [[13, 18], [18, 13], [18, 23]] {
        let mut first = start(&s);
        let day = DayState {
            day: 0,
            awake: true,
            until: at(0, 23, 30),
            tries: vec![],
        };
        first.days.insert("reed".into(), day);
        let mut l = first.clone();
        for (n, hour) in [(1, hours[0]), (3, hours[1])] {
            let minute = if hour == 23 { 45 } else { 0 };
            speak(&s, &mut l, offer(at(0, hour, minute), "pier"));
            speak(&s, &mut l, answer(n, true));
        }
        let turns = l.meeting.as_ref().unwrap().turns.clone();
        let close = finish(&s, &l);
        assert_eq!(close.agreed.len(), 2);
        let key = due(&s, &l).unwrap().key();
        for gone in [1, 3] {
            let mut left = first.clone();
            for t in turns.iter().filter(|t| t.n != gone) {
                push(&s, &mut left, &Body::Turn(t.clone()));
            }
            let end = record(left.seq + 1, &key, AT, &Body::Close(close.clone()));
            left.apply(&s, &end).unwrap();
            let there = |n: usize| left.plans.contains_key(&format!("{key}#{n}"));
            assert_eq!([there(0), there(1)], [gone == 3, gone == 1], "{hours:?}");
            // Nor does it stay in what they mean to do today.
            let tries = left.days["reed"].tries.iter();
            let today = tries.filter_map(|t| t.plan.clone());
            assert!(today.into_iter().all(|id| left.plans.contains_key(&id)));
        }
    }
}

#[test]
fn what_they_agreed_on_twice_is_one_plan_until_both_are_taken_back() {
    let mut s = setting();
    s.rules.turns = 4;
    // Two hours that pass while they talk both become the end of the talk.
    for times in [[(18, 0), (18, 0)], [(12, 1), (12, 2)]] {
        let first = start(&s);
        let mut l = first.clone();
        for (n, (hour, minute)) in [(1, times[0]), (3, times[1])] {
            speak(&s, &mut l, offer(at(0, hour, minute), "pier"));
            speak(&s, &mut l, answer(n, true));
        }
        let turns = l.meeting.as_ref().unwrap().turns.clone();
        let close = finish(&s, &l);
        assert_eq!(close.agreed.len(), 1, "{times:?}");
        let key = due(&s, &l).unwrap().key();
        for (gone, plans) in [(vec![], 1), (vec![1], 1), (vec![3], 1), (vec![1, 3], 0)] {
            let mut left = first.clone();
            for t in turns.iter().filter(|t| !gone.contains(&t.n)) {
                push(&s, &mut left, &Body::Turn(t.clone()));
            }
            let end = record(left.seq + 1, &key, AT, &Body::Close(close.clone()));
            left.apply(&s, &end).unwrap();
            let made = left.plans.keys().filter(|id| id.starts_with(&key));
            assert_eq!(made.count(), plans, "{times:?} without {gone:?}");
        }
    }
}

#[test]
fn two_silences_with_a_line_taken_back_between_them_end_nothing() {
    let mut s = setting();
    s.rules.turns = 6;
    let mut l = start(&s);
    let first = l.clone();
    let quiet = give_up(&s, &l, &due(&s, &l).unwrap());
    push(&s, &mut l, &quiet);
    speak(&s, &mut l, say("Hm?"));
    let quiet = give_up(&s, &l, &due(&s, &l).unwrap());
    push(&s, &mut l, &quiet);
    speak(&s, &mut l, offer(at(0, 15, 0), "pier"));
    speak(&s, &mut l, answer(4, true));
    let turns = l.meeting.as_ref().unwrap().turns.clone();
    let mut left = first;
    for t in turns.iter().filter(|t| t.n != 2) {
        push(&s, &mut left, &Body::Turn(t.clone()));
    }
    assert_eq!(left.meeting.as_ref().unwrap().turns.len(), 4);
    speak(&s, &mut left, say("Bye."));
    assert_eq!(finish(&s, &left).agreed.len(), 1);
}

#[test]
fn a_kept_agreement_outlives_the_goodbye_but_not_its_own_words() {
    let mut s = setting();
    s.rules.turns = 4;
    let first = start(&s);
    let mut l = first.clone();
    speak(&s, &mut l, offer(at(0, 15, 0), "pier"));
    speak(&s, &mut l, answer(1, true));
    speak(&s, &mut l, say("See you."));
    speak(&s, &mut l, say("Bye."));
    let turns = l.meeting.as_ref().unwrap().turns.clone();
    let (key, close) = (due(&s, &l).unwrap().key(), Body::Close(finish(&s, &l)));
    let id = format!("{key}#0");
    for (gone, stands) in [(3, true), (2, true), (1, false), (0, false)] {
        let mut left = first.clone();
        let rest = turns.iter().enumerate().filter(|(i, _)| *i != gone);
        for (_, t) in rest {
            push(&s, &mut left, &Body::Turn(t.clone()));
        }
        let end = record(left.seq + 1, &key, AT, &close);
        left.apply(&s, &end).unwrap();
        assert_eq!(left.plans.contains_key(&id), stands, "without line {gone}");
        assert!(left.meeting.is_none());
    }
}

#[test]
fn about_one_plan_the_last_word_counts() {
    let mut s = setting();
    s.rules.turns = 4;
    s.promises = vec![Promise {
        agents: vec!["kite".into(), "reed".into()],
        aim: "Read the gauge.".into(),
        next: Next {
            at: AT + 3 * HOUR,
            place: "pier".into(),
            what: "Reads the gauge.".into(),
        },
        since: MIDNIGHT,
    }];
    let moved = AT + 2 * HOUR;
    let mut later = offer(moved, "pier");
    later["offer"]["plan"] = json!("promise#0");
    let mut cancel = later.clone();
    cancel["offer"]["over"] = json!(true);
    for (first, last, state, next) in [
        (&cancel, &later, PlanState::Open, Some(moved)),
        (&later, &cancel, PlanState::Dropped, None),
    ] {
        let mut l = start(&s);
        speak(&s, &mut l, first.clone());
        speak(&s, &mut l, answer(1, true));
        speak(&s, &mut l, last.clone());
        speak(&s, &mut l, answer(3, true));
        let c = finish(&s, &l);
        assert_eq!(c.agreed.len(), 1);
        push(&s, &mut l, &Body::Close(c.clone()));
        let plan = &l.plans["promise#0"];
        if next.is_some() {
            // "Today" is the day they spoke, even where the talk ends after midnight.
            assert_eq!((plan.worded, plan.set), (Some(c.at), c.until));
        }
        assert_eq!(plan.state, state);
        assert_eq!(plan.next.as_ref().map(|n| n.at), next);
    }
}

#[test]
fn without_the_last_word_the_one_before_it_counts() {
    let mut s = setting();
    s.rules.turns = 4;
    s.promises = vec![Promise {
        agents: vec!["kite".into(), "reed".into()],
        aim: "Read the gauge.".into(),
        next: Next {
            at: AT + 3 * HOUR,
            place: "pier".into(),
            what: "Reads the gauge.".into(),
        },
        since: MIDNIGHT,
    }];
    let first = start(&s);
    let mut l = first.clone();
    for (n, hours) in [(1, 2), (3, 4)] {
        let mut moved = offer(AT + hours * HOUR, "pier");
        moved["offer"]["plan"] = json!("promise#0");
        speak(&s, &mut l, moved);
        speak(&s, &mut l, answer(n, true));
    }
    let turns = l.meeting.as_ref().unwrap().turns.clone();
    let (key, close) = (due(&s, &l).unwrap().key(), Body::Close(finish(&s, &l)));
    for (gone, hours) in [
        (&[][..], 4),
        (&[3], 2),
        (&[2], 2),
        (&[1], 4),
        (&[0], 4),
        (&[1, 3], 3),
    ] {
        let mut left = first.clone();
        for (_, t) in turns.iter().enumerate().filter(|(i, _)| !gone.contains(i)) {
            push(&s, &mut left, &Body::Turn(t.clone()));
        }
        let end = record(left.seq + 1, &key, AT, &close);
        left.apply(&s, &end).unwrap();
        let next = left.plans["promise#0"].next.as_ref().unwrap();
        assert_eq!(next.at, AT + hours * HOUR, "without {gone:?}");
    }
}

#[test]
fn what_is_left_of_a_talk_counts_as_if_nothing_else_was_said() {
    let mut s = setting();
    s.rules.turns = 6;
    s.promises = [5, 7]
        .map(|hours| Promise {
            agents: vec!["kite".into(), "reed".into()],
            aim: "Read the gauge.".into(),
            next: Next {
                at: AT + hours * HOUR,
                place: "pier".into(),
                what: "Reads the gauge.".into(),
            },
            since: MIDNIGHT,
        })
        .into();
    let first = start(&s);
    let mut l = first.clone();
    // The first two collide, so their order decides which one the day holds.
    for (n, plan, minutes) in [(1, 0, 120), (3, 1, 150), (5, 0, 240)] {
        let mut moved = offer(AT + minutes * MINUTE, "pier");
        moved["offer"]["plan"] = json!(format!("promise#{plan}"));
        speak(&s, &mut l, moved);
        speak(&s, &mut l, answer(n, true));
    }
    let turns = l.meeting.as_ref().unwrap().turns.clone();
    let end = finish(&s, &l);
    for gone in 0..6 {
        let mut left = first.clone();
        for (_, t) in turns.iter().enumerate().filter(|(i, _)| *i != gone) {
            push(&s, &mut left, &Body::Turn(t.clone()));
        }
        let kept = standing(&s, &left, &end).into_iter().map(|(_, o)| o);
        let r = left.meeting.as_ref().unwrap();
        let afresh = agreed(&s, &left, r, end.until);
        assert_eq!(kept.collect::<Vec<_>>(), afresh, "without line {gone}");
        assert_eq!(afresh.len(), 2 - usize::from((2..4).contains(&gone)));
    }
}

#[test]
fn a_talk_is_not_over_once_each_has_said_their_piece() {
    let s = setting();
    let l = start(&s);
    let run = *ask(&s, &l, &due(&s, &l).unwrap(), &minds()).unwrap().first;
    let told = |part: &str| run.instructions.contains(part);
    assert!(!told("one short turn") && !told("when you have said what you wanted"));
    for part in [
        "several sentences when there is something to explain, tell or work out",
        "having said a thing once does not settle it: stay to hear how they take it",
        "A first no is seldom the end of it",
        "one refusal or a plan to talk again is not yet that",
        "you may leave at any moment",
    ] {
        assert!(told(part), "{part}");
    }
    assert!(!told("settled or refused"));
    assert!(told("When turns_left is 1, leaves is always true"));
}

#[test]
fn a_talk_settles_what_it_can_and_ends_on_a_goodbye_of_both() {
    let mut s = setting();
    s.rules.turns = Rules::default().turns;
    let mut l = start(&s);
    let run = *ask(&s, &l, &due(&s, &l).unwrap(), &minds()).unwrap().first;
    for part in [
        "do it now instead of putting it off",
        "nothing you ask, offer or bring up in that turn will be worked out",
        "take your leave as you would with leaves still false",
        "never draw out a talk that is over",
        "When closing is true, few are left: open nothing new",
        "still settle what is open between you",
        "how to reach each other",
    ] {
        assert!(run.instructions.contains(part), "{part}");
    }
    // An unhurried talk has room for this before the limit ends it.
    for n in 1..=17 {
        speak(&s, &mut l, say(&format!("Line {n}.")));
    }
    speak(&s, &mut l, say("Goodbye, then."));
    let mut bye = say("Goodbye.");
    bye["leaves"] = json!(true);
    speak(&s, &mut l, bye);
    assert!(matches!(due(&s, &l), Some(Due::Turn { n: 20, .. })));
    speak(&s, &mut l, say("Take care."));
    assert_eq!(finish(&s, &l).ending, Ending::Left);
}

#[test]
fn a_talk_starts_closing_late_however_short_it_may_be() {
    // At most a third of any talk and at most two lines each.
    let any = (1..=48).map(|turns| {
        let last = (turns / 3).min(4);
        (turns, (last > 0).then(|| turns + 1 - last))
    });
    let known = [
        (2, None),
        (4, Some(4)),
        (6, Some(5)),
        (9, Some(7)),
        (11, Some(9)),
        (12, Some(9)),
        (13, Some(10)),
        (20, Some(17)),
    ];
    for (turns, first) in known.into_iter().chain(any) {
        let mut s = setting();
        s.rules.turns = turns;
        let mut l = start(&s);
        let mut closing = vec![];
        for n in 1..=turns {
            let run = *ask(&s, &l, &due(&s, &l).unwrap(), &minds()).unwrap().first;
            let input: Value = serde_json::from_str(&run.input).unwrap();
            if input["closing"] == true {
                closing.push(n);
            }
            speak(&s, &mut l, say(&format!("Line {n}.")));
        }
        let expected: Vec<_> = first.map_or(vec![], |f| (f..=turns).collect());
        assert_eq!(closing, expected, "{turns} turns");
    }
}

#[test]
fn where_one_stands_with_the_other_is_theirs_to_show() {
    let s = setting();
    let l = start(&s);
    let run = *ask(&s, &l, &due(&s, &l).unwrap(), &minds()).unwrap().first;
    let input: Value = serde_json::from_str(&run.input).unwrap();
    assert_eq!(input["toward"]["closeness"], "Likes the calm.");
    assert!(
        run.instructions
            .contains("toward.closeness is where you stand")
    );
    // The other's view of them is not theirs to see.
    assert!(!run.input.contains("Trusts the eye"));
}

#[test]
fn wants_are_optional_in_a_character_sheet() {
    let sheet = |more: Value| {
        let mut sheet =
            json!({"id":"guard","name":"Guard","home":"pier","wakes":480,"sleeps":1320});
        sheet
            .as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        serde_json::from_value::<Character>(sheet)
    };
    assert!(sheet(json!({})).unwrap().wants.is_empty());
    let guard = sheet(json!({"wants":["The toll"],"secrets":["Takes bribes"]})).unwrap();
    assert_eq!(
        (guard.wants, guard.secrets),
        (vec!["The toll".into()], vec!["Takes bribes".into()])
    );
    assert!(sheet(json!({"want":["The toll"]})).is_err());
}

#[test]
fn even_the_highest_turn_limit_can_be_counted_down() {
    let mut s = setting();
    s.rules.turns = u32::MAX;
    let l = start(&s);
    let runs = ask(&s, &l, &due(&s, &l).unwrap(), &minds()).unwrap();
    let input: Value = serde_json::from_str(&runs.first.input).unwrap();
    assert_eq!(input["turns_left"], u32::MAX);
}

#[test]
fn a_talk_ends_on_a_whole_minute() {
    let mut s = setting();
    s.rules.turns = 3;
    let mut l = start(&s);
    for line in ["One.", "Two.", "Three."] {
        speak(&s, &mut l, say(line));
    }
    assert_eq!(finish(&s, &l).until, AT + 2 * MINUTE);
    let chat = Due::Chat {
        at: AT,
        encounter: encounter(Meaning::Everyday),
    };
    let Body::Chat(chat) = give_up(&s, &l, &chat) else {
        panic!()
    };
    assert_eq!(chat.until, AT + MINUTE);
}

#[test]
fn running_meeting_excludes_another_until_close() {
    let mut s = setting();
    s.rules.turns = 1;
    let mut l = start(&s);
    let mut next = encounter(Meaning::Unsettled);
    next.agents = ["fern".into(), "moss".into()];
    l.waiting.push((AT, next.clone()));
    let mut second = open(&s, &l, AT, &next, &[]);
    assert!(!second.held);
    second.held = true;
    push(&s, &mut l, &Body::Open(second));
    assert_eq!(due(&s, &l).unwrap().key(), format!("meet/{AT}/kite+reed/1"));
    speak(&s, &mut l, say("transient-line"));
    let c = finish(&s, &l);
    push(&s, &mut l, &Body::Close(c));
    assert_eq!(
        due(&s, &l),
        Some(Due::Open {
            at: AT,
            encounter: next
        })
    );
    assert!(!json!(l).to_string().contains("transient-line"));
}

#[test]
fn visitor_then_open_matter_then_first_id() {
    let s = setting();
    let mut l = start(&s);
    l.meeting.as_mut().unwrap().open.encounter.sought_by = None;
    l.matters.clear();
    let first = |l: &Life| match due(&s, l).unwrap() {
        Due::Turn { agent, .. } => agent,
        _ => panic!(),
    };
    assert_eq!(first(&l), "kite");
    l.matters.insert(
        "lost".into(),
        Matter {
            of: "reed".into(),
            toward: "kite".into(),
            text: "lost".into(),
            opened: 1,
            settled: None,
        },
    );
    assert_eq!(first(&l), "reed");
    l.meeting.as_mut().unwrap().open.encounter.sought_by = Some("kite".into());
    assert_eq!(first(&l), "kite");
    l.meeting.as_mut().unwrap().open.encounter.sought_by = Some("reed".into());
    l.matters.get_mut("lost").unwrap().settled = Some(2);
    assert_eq!(first(&l), "reed");
}

#[test]
fn replay_resumes_each_number_and_stops_at_limit() {
    let mut s = setting();
    s.rules.turns = 4;
    let mut e = encounter(Meaning::First);
    e.sought_by = Some("reed".into());
    let mut log = vec![("tick".into(), AT, tick(vec![e]))];
    let mut l = fold(&s, &log);
    let step = due(&s, &l).unwrap();
    let o = read(&s, &l, &step, &[]).unwrap();
    push(&s, &mut l, &o);
    log.push((step.key(), AT, o));
    for (n, id) in [(1, "reed"), (2, "kite"), (3, "reed"), (4, "kite")] {
        let replay = fold(&s, &log);
        let step = Due::Turn {
            meeting: format!("meet/{AT}/kite+reed"),
            n,
            agent: id.into(),
        };
        assert_eq!(due(&s, &replay), Some(step.clone()));
        let b = script(&s, &replay, &[say("Oh?")]).unwrap();
        assert_eq!(b, script(&s, &l, &[say("Oh?")]).unwrap());
        push(&s, &mut l, &b);
        log.push((step.key(), AT, b));
    }
    assert_eq!(fold(&s, &log), l);
    assert_eq!(finish(&s, &l).ending, Ending::Limit);
}

fn offer(at: Ms, place: &str) -> Value {
    let mut v = say("Meet later?");
    v["offer"] = json!({"aim":"check tide","next":{"what":"read scale","place":place,
        "days":(at - MIDNIGHT) / (24 * HOUR),
        "at":format!("{:02}:{:02}", (at - MIDNIGHT) / HOUR % 24, (at - MIDNIGHT) / MINUTE % 60)}});
    v
}

fn answer(n: u32, yes: bool) -> Value {
    let mut v = say("You already agreed.");
    v["answer"] = json!({"offer":n,"yes":yes});
    v
}

#[test]
fn claims_wrong_numbers_self_answers_and_refusals_make_no_plan() {
    let mut s = setting();
    s.rules.turns = 6;
    for reply in [say("You agreed."), answer(1, false)] {
        let mut l = start(&s);
        speak(&s, &mut l, offer(AT + HOUR, "pier"));
        assert_eq!(speak(&s, &mut l, answer(9, true)).answer, None);
        assert_eq!(speak(&s, &mut l, answer(1, true)).answer, None);
        speak(&s, &mut l, reply.clone());
        speak(&s, &mut l, say("Fine."));
        speak(
            &s,
            &mut l,
            if reply["answer"].is_null() {
                say("Bye.")
            } else {
                answer(1, true)
            },
        );
        assert!(finish(&s, &l).agreed.is_empty());
    }
}

#[test]
fn two_people_move_or_end_the_plan_they_share_only_together() {
    let mut s = setting();
    s.rules.turns = 2;
    let step = |hour| Next {
        at: at(0, hour, 0),
        place: "pier".into(),
        what: "Unroll the chart.".into(),
    };
    s.promises = [["reed", "kite"], ["reed", "fern"]]
        .map(|pair| Promise {
            agents: pair.map(Into::into).into(),
            aim: "Compare the charts.".into(),
            next: step(15),
            since: MIDNIGHT,
        })
        .into();
    let ask_for = |plan: &str, over: bool| {
        let mut v = offer(at(0, 17, 0), "cafe");
        v["offer"]["plan"] = json!(plan);
        v["offer"]["over"] = json!(over);
        v
    };
    let after = |line: Value, yes: bool| {
        let mut l = start(&s);
        speak(&s, &mut l, line);
        speak(&s, &mut l, answer(1, yes));
        for id in ["kite", "reed"] {
            let tries = vec![Attempt {
                at: at(0, 15, 0),
                until: at(0, 16, 0),
                place: "pier".into(),
                what: "Unroll the chart.".into(),
                with: vec![],
                plan: Some("promise#0".into()),
            }];
            let day = DayState {
                day: 0,
                awake: true,
                until: at(0, 23, 0),
                tries,
            };
            l.days.insert(id.into(), day);
        }
        let b = Body::Close(finish(&s, &l));
        push(&s, &mut l, &b);
        l
    };
    let moved = after(ask_for("promise#0", false), true);
    assert_eq!(moved.plans.len(), 3, "two promises and a seed, nothing new");
    assert_eq!(
        moved.plans["promise#0"].next.as_ref().unwrap().at,
        at(0, 17, 0)
    );
    let ended = after(ask_for("promise#0", true), true);
    assert_eq!(ended.plans["promise#0"].state, PlanState::Dropped);
    let refused = after(ask_for("promise#0", true), false);
    assert_eq!(refused.plans["promise#0"].next, Some(step(15)));
    for id in ["kite", "reed"] {
        let hours = |l: &Life| l.days[id].tries.iter().map(|a| a.at).collect::<Vec<_>>();
        assert_eq!(hours(&moved), [at(0, 17, 0)]);
        assert!(hours(&ended).is_empty());
        assert_eq!(hours(&refused), [at(0, 15, 0)]);
    }
    // Reed's plan with Fern is not Kite's to end or move.
    let others = after(ask_for("promise#1", true), true);
    assert_eq!(others.plans["promise#1"].next, Some(step(15)));
    let new = after(ask_for("promise#1", false), true);
    assert_eq!(new.plans["promise#1"].next, Some(step(15)));
    assert_eq!(new.plans.len(), 4);
}

#[test]
fn a_gesture_without_a_word_is_a_turn_but_nothing_at_all_is_not() {
    let s = setting();
    let mut l = start(&s);
    let mut v = say("");
    v["does"] = json!("Holds up a note that reads: how hot?");
    let words = speak(&s, &mut l, v);
    assert!(words.say.is_empty() && words.does.is_some());
    assert!(script(&s, &l, &[say("")]).is_err());
    // A line that is too long is not passed off as a mere gesture.
    let mut long = say(&"é".repeat(1025));
    long["does"] = json!("Waves.");
    assert!(script(&s, &l, &[long]).is_err());
}

#[test]
fn line_breaks_in_an_answer_become_spaces() {
    let s = setting();
    let mut l = start(&s);
    let mut v = say("First this.\r\n\nThen that.\u{2028}And you?\n");
    v["does"] = json!("Waves,\nthen sits.");
    let words = speak(&s, &mut l, v);
    assert_eq!(words.say, "First this. Then that. And you?");
    assert_eq!(words.does.as_deref(), Some("Waves, then sits."));
}

#[test]
fn delayed_yes_survives_close_failure_with_same_day_step() {
    let s = setting();
    let mut l = start(&s);
    speak(&s, &mut l, offer(AT + HOUR, "pier"));
    speak(&s, &mut l, say("When?"));
    let mut bye = say("In an hour.");
    bye["leaves"] = json!(true);
    speak(&s, &mut l, bye);
    speak(&s, &mut l, answer(1, true));
    let c = finish(&s, &l);
    assert_eq!(c.ending, Ending::Left);
    assert_eq!((l.now, c.at, c.until), (AT, AT, AT + 2 * MINUTE));
    assert_eq!(c.agreed.len(), 1);
    assert_eq!(c.agreed[0].next.as_ref().unwrap().at, AT + HOUR);
}

#[test]
fn invalid_step_loses_only_the_step_and_bad_lines_retry() {
    let s = setting();
    let mut l = start(&s);
    for bad in [" ", "\n", &"é".repeat(1025)] {
        assert!(script(&s, &l, &[say(bad)]).is_err());
    }
    for (at, place) in [(AT - 1, "pier"), (AT + HOUR, "nowhere")] {
        let mut v = offer(at, place);
        v["say"] = json!("\"Later?\"");
        v["does"] = json!("\n");
        let w = speak(&s, &mut l, v);
        assert_eq!(w.say, "\"Later?\"");
        assert_eq!(w.does, None);
        assert_eq!(
            w.offer,
            Some(Offer {
                plan: None,
                over: false,
                aim: "check tide".into(),
                next: None,
                basis: None,
            })
        );
    }
}

#[test]
fn what_an_offer_leans_on_is_dated_for_reading_and_never_in_the_step() {
    let mut s = setting();
    s.rules.turns = 2;
    let what = "Pass today's mark.";
    let day = format!(" (Written on {}.)", s.stamp(AT));
    let mut line = offer(AT + 24 * HOUR, "pier");
    line["offer"]["aim"] = json!(what);
    // A note copied from what they were shown is no part of the step.
    line["offer"]["next"]["what"] = json!(format!("{what}{day}"));
    let mut l = start(&s);
    let mut copied = line.clone();
    copied["offer"]["aim"] = json!(format!("{what}{day}"));
    let made = speak(&s, &mut l, copied).offer.unwrap();
    assert_eq!(
        (made.aim.as_str(), made.next.unwrap().what.as_str()),
        (what, what)
    );
    speak(&s, &mut l, answer(1, true));
    let end = finish(&s, &l);
    push(&s, &mut l, &Body::Close(end));
    let (id, plan) = l.plans.iter().find(|(_, p)| p.aim == what).unwrap();
    let on = |hours: u64| plan.coming(&s, AT + hours * HOUR).unwrap().what;
    assert_eq!(on(1), what);
    assert_eq!(on(24), format!("{what}{day}"));
    // They name the plan again. Its aim keeps its date and is not taken for what they do.
    let mut again = start(&s);
    again.plans.insert(id.clone(), plan.clone());
    line["offer"]["plan"] = json!(id);
    line["offer"]["next"]["what"] = json!("Read the scale.");
    let made = speak(&s, &mut again, line).offer.unwrap();
    assert_eq!(made.aim, format!("{what}{day}"));
    assert_eq!(made.next.unwrap().what, "Read the scale.");
}

#[test]
fn consecutive_silences_close_without_inventing_a_scene() {
    let s = setting();
    let mut l = start(&s);
    for _ in 0..2 {
        let b = give_up(&s, &l, &due(&s, &l).unwrap());
        push(&s, &mut l, &b);
    }
    let step = due(&s, &l).unwrap();
    assert!(ask(&s, &l, &step, &minds()).is_err());
    let Body::Close(c) = read(&s, &l, &step, &[]).unwrap() else {
        panic!()
    };
    assert_eq!(c.ending, Ending::Silent);
    assert_eq!(c.until, AT + MINUTE);
    assert!(c.what.is_none() && c.sides.is_empty() && c.agreed.is_empty());
}

#[test]
fn a_spoken_line_resets_silence_and_still_needs_three_accounts() {
    let s = setting();
    let mut l = start(&s);
    for n in 1..=4 {
        if n == 2 {
            speak(&s, &mut l, say("Anyone?"));
        } else {
            let step = due(&s, &l).unwrap();
            assert!(matches!(step, Due::Turn { .. }));
            let silent = give_up(&s, &l, &step);
            push(&s, &mut l, &silent);
        }
    }
    assert_eq!(finish(&s, &l).ending, Ending::Silent);
    let step = due(&s, &l).unwrap();
    assert_eq!(ask(&s, &l, &step, &minds()).unwrap().iter().count(), 3);
    assert!(read(&s, &l, &step, &[]).is_err());
}

#[test]
fn what_one_told_the_other_comes_back_only_in_their_next_talk() {
    const MINE: &str = "I asked 300 for the map. Reed said 250 was his limit.";
    const THEIRS: &str = "I offered 250 and no more. Kite wanted 300.";
    let mut s = setting();
    s.rules.turns = 2;
    let mut l = start(&s);
    speak(&s, &mut l, say("300 for the map."));
    speak(&s, &mut l, say("250 is my limit."));
    let runs = ask(&s, &l, &due(&s, &l).unwrap(), &minds()).unwrap();
    // A first talk is asked as it was, and residents settle things by offers, not by this.
    assert!(!runs.first.instructions.contains("terms") && !runs.first.input.contains("terms"));
    for (run, part) in [
        (&*runs.first, "an offer of one is never told as the other's"),
        (&runs.others[0], "What you offered was never theirs"),
    ] {
        assert!(run.instructions.contains(part), "{part}");
    }
    let account =
        |told: &str| json!({"spoke":null,"told":[told],"heard":[],"matters":{"held":[],"new":[]}});
    let what = json!({"what":"Kite asked 300 and Reed offered 250."});
    let b = script(&s, &l, &[what, account(MINE), account(THEIRS)]).unwrap();
    push(&s, &mut l, &b);

    let meets = |other: &str| {
        let mut e = encounter(Meaning::Sought);
        e.agents = [other.into(), "reed".into()];
        let tick = Body::Tick(Tick {
            at: AT + HOUR,
            verdicts: vec![],
            sights: vec![],
            encounters: vec![e.clone()],
        });
        let mut l = l.clone();
        l.apply(&s, &record(l.seq + 1, "tick/2", AT + HOUR, &tick))
            .unwrap();
        let held = open(&s, &l, AT + HOUR, &e, &[]);
        push(&s, &mut l, &Body::Open(held));
        l
    };
    let turn = |l: &Life| {
        let run = *ask(&s, l, &due(&s, l).unwrap(), &minds()).unwrap().first;
        let input: Value = serde_json::from_str(&run.input).unwrap();
        (run.instructions, input)
    };
    let mut again = meets("kite");
    let mut asked = vec![];
    for _ in 0..2 {
        let (told, input) = turn(&again);
        let own = if input["you"] == "kite" { MINE } else { THEIRS };
        assert_eq!(
            input["told"][0]["told"],
            json!([own]),
            "each their own notes"
        );
        assert!(told.contains("Stand by all of it."));
        asked.push(input["you"].clone());
        speak(&s, &mut again, say("About that map."));
    }
    assert_ne!(asked[0], asked[1]);
    // Someone else hears nothing of it, and nothing says that there is something.
    let mut stranger = meets("fern");
    for _ in 0..2 {
        let (told, input) = turn(&stranger);
        assert!(input.get("told").is_none() && !told.contains("Stand by all of it."));
        assert!(!input["brief"]["always"].to_string().contains("300"));
        speak(&s, &mut stranger, say("Hello."));
    }
}
