// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::life::support::*;
use psys_outlets::{Json, run::Private};

#[test]
fn wake_shows_local_context_and_held_plans() {
    let s = promise();
    let mut life = Life::start(&s);
    life.plans.get_mut("promise#0").unwrap().state = PlanState::Held;
    life.stays.insert(
        "reed".into(),
        Stay {
            place: "pier".into(),
            what: None,
            from: MIDNIGHT,
            busy_until: MIDNIGHT,
            talk_until: 0,
            back_at: 0,
            heading: None,
            plan: None,
        },
    );
    let input: Value = parse(&request(&s, &life, &wake()).input).unwrap();
    assert_eq!(input["now"], "2026-03-02 Monday 07:30");
    assert_eq!(input["bedtime"], "2026-03-02 Monday 23:30");
    assert_eq!(input["plans"]["seed#0"]["aim"], s.seeds[0].aim);
    assert_eq!(input["places"][0]["open"], json!([["09:00", "22:00"]]));
    assert_eq!(input["places"][0]["travel_minutes"], 20);
    assert_eq!(input["people"][0]["id"], "kite");
    assert_eq!(
        input["people"][0]["toward"]["closeness"],
        "Trusts the eye, not the promises."
    );
    assert_eq!(input["unanswered"], json!(["promise#0"]));
    assert_eq!(input["plans"]["promise#0"]["state"], "held");
    assert_eq!(input["today"], json!([]));
}

#[test]
fn each_run_sees_only_its_own_private_material() {
    let (s, mut life) = changed_day();
    life.apply(
        &s,
        &record(
            3,
            "in/note@1",
            at(0, 11, 0),
            &Body::In(In {
                source: "note".into(),
                revision: 1,
                author: "visitor".into(),
                to: vec!["kite".into()],
                text: "Other letter.".into(),
                at: at(0, 11, 0),
            }),
        ),
    )
    .unwrap();
    for due in [wake(), rethink(), night()] {
        let run = request(&s, &life, &due);
        let input: Value = parse(&run.input).unwrap();
        assert_eq!(run.lane.0, "life_day/reed");
        assert_eq!(input["remembered"], json!(["Mine."]));
        assert_eq!(input["known"]["always"], json!(s.cast[3].knows));
        for secret in [
            "Draws coastal maps.",
            &s.cast[1].knows[0],
            "Other letter.",
            "Hidden.",
        ] {
            assert!(!run.input.contains(secret) && !run.instructions.contains(secret));
        }
    }
}

#[test]
fn a_day_is_chosen_knowing_what_nobody_else_knows() {
    let mut s = setting();
    let shared = "The bridge is closed.".to_owned();
    for person in &mut s.cast {
        person.knows.push(shared.clone());
    }
    let reed = s.person("reed").unwrap();
    assert!(reed.knows.contains(&shared));
    let input: Value = parse(&request(&s, &Life::start(&s), &wake()).input).unwrap();
    assert_eq!(input["only_you_know"], json!([reed.knows[0]]));
}

#[test]
fn only_shown_posts_are_read_and_commentable() {
    let s = setting();
    let mut life = Life::start(&s);
    for seq in [1, 2, 3] {
        life.posts.insert(
            seq,
            Post {
                author: "kite".into(),
                text: format!("Post {seq}"),
                at: MIDNIGHT,
                source: None,
                comments: vec![],
                read_by: BTreeSet::new(),
            },
        );
    }
    let due = wake();
    let d = Day::new(&s, &life, &due).unwrap();
    let mut agenda = d.agenda();
    agenda.unread = vec![1, 3];
    let mut input = d.morning(agenda, &minds(), &[]);
    assert_eq!(
        input["posts"][0],
        json!({"seq":1,"author":"kite","text":"Post 1"})
    );
    input["step"] = json!(due.key());
    input["agent"] = json!("reed");
    let mut run = request(&s, &life, &due);
    run.input = input.to_string();
    let reply = Json(
        json!({"tries":[],"plans":[],"comments":[{"post":2,"text":"No."},
        {"post":3,"text":"\"Hello\""},{"post":1,"text":"\n"}]})
        .to_string(),
    );
    let Body::Wake(w) = read(
        &s,
        &life,
        &due,
        &[Asked {
            run: &run,
            answer: &reply,
        }],
    )
    .unwrap() else {
        panic!()
    };
    assert_eq!(w.read, [1, 3]);
    assert_eq!(
        w.comments,
        [Comment {
            post: 3,
            text: "\"Hello\"".into()
        }]
    );
}

#[test]
fn schemas_close_and_require_every_object_field() {
    fn check(v: &Value) {
        if let Some(fields) = v.as_object() {
            if v["type"] == "object" || fields.contains_key("properties") {
                assert_eq!(v["additionalProperties"], false);
                let keys: BTreeSet<_> = v["properties"]
                    .as_object()
                    .unwrap()
                    .keys()
                    .map(String::as_str)
                    .collect();
                let required: BTreeSet<_> = v["required"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|s| s.as_str().unwrap())
                    .collect();
                assert_eq!(keys, required);
            }
            fields.values().for_each(check);
        } else if let Some(array) = v.as_array() {
            array.iter().for_each(check);
        }
    }
    let s = setting();
    for due in [wake(), rethink(), night()] {
        let schema: Value = parse(&request(&s, &Life::start(&s), &due).shape.schema.0).unwrap();
        assert_eq!(schema["type"], "object");
        check(&schema);
    }
}

fn wake() -> Due {
    Due::Wake {
        agent: "reed".into(),
        day: 0,
        at: at(0, 7, 30),
    }
}

fn rethink() -> Due {
    Due::Rethink {
        agent: "reed".into(),
        day: 0,
        at: at(0, 10, 0),
        about: vec![2],
    }
}

fn night() -> Due {
    Due::Sleep {
        agent: "reed".into(),
        day: 0,
        at: at(0, 23, 30),
    }
}

fn promise() -> Setting {
    let mut s = setting();
    s.promises.push(Promise {
        agents: vec!["reed".into(), "kite".into()],
        aim: "Find out whether I can trust Kite.".into(),
        next: Next {
            at: at(0, 12, 0),
            place: "pier".into(),
            what: "Unroll the chart.".into(),
        },
        since: MIDNIGHT,
    });
    s
}

fn answer(s: &Setting, l: &Life, d: &Due, v: Value) -> Result<Body, WorkerError> {
    let runs = ask(s, l, d, &minds())?;
    read(
        s,
        l,
        d,
        &[Asked {
            run: &runs.first,
            answer: &Json(v.to_string()),
        }],
    )
}

fn request(s: &Setting, l: &Life, d: &Due) -> Box<Private> {
    let minds = Minds {
        remembered: vec![
            ("reed".into(), "Mine.".into()),
            ("kite".into(), "Hidden.".into()),
        ],
        ..minds()
    };
    let runs = ask(s, l, d, &minds).unwrap();
    assert_eq!(runs.iter().count(), 1);
    runs.first
}

fn attempt(start: &str, end: &str) -> Value {
    json!({"at":start,"until":end,"place":"cafe","what":"Turn the page.","with":[]})
}

#[test]
fn forgotten_promise_displaces_overlap_without_exposing_aim() {
    let s = promise();
    let Body::Wake(w) = answer(
        &s,
        &Life::start(&s),
        &wake(),
        json!({
            "tries":[attempt("11:30","12:30")],"plans":[],"comments":[]
        }),
    )
    .unwrap() else {
        panic!()
    };
    let (before, date) = w.tries.split_first().unwrap();
    // It ends when they have to leave for the date.
    assert_eq!((before.at, before.until), (at(0, 11, 30), at(0, 11, 40)));
    assert_eq!(
        date,
        [Attempt {
            at: at(0, 12, 0),
            until: at(0, 13, 0),
            place: "pier".into(),
            what: "Unroll the chart.".into(),
            with: vec!["kite".into()],
            plan: Some("promise#0".into())
        }]
    );
}

#[test]
fn moving_a_promise_frees_its_old_hour() {
    let mut s = promise();
    s.promises[0].agents = vec!["reed".into()];
    let Body::Wake(w) = answer(&s,&Life::start(&s),&wake(),json!({
        "tries":[attempt("12:00","13:00")],"plans":[
            {"move":"done","plan":"promise#0"},
            {"move":"next","plan":"promise#0","next":{"days":1,"at":"10:30","what":"Walk.","place":"pier"}}
        ],"comments":[]
    })).unwrap() else {panic!()};
    assert!(matches!(&w.plans[..],[PlanMove::Next {next,..}] if next.at == at(1,10,30)));
    assert!(matches!(&w.tries[..],[a] if a.plan.is_none() && a.place=="cafe"));
}

#[test]
fn a_shared_step_waits_until_the_other_is_awake_to_hear_of_it() {
    let s = promise();
    let mut asleep = Life::start(&s);
    asleep.days.insert(
        "kite".into(),
        DayState {
            day: 0,
            awake: false,
            until: at(0, 8, 0),
            tries: vec![],
        },
    );
    // Before the first waking there is no state, only the usual hour.
    for mut life in [Life::start(&s), asleep] {
        life.plans.get_mut("promise#0").unwrap().next = None;
        let input: Value = parse(&request(&s, &life, &wake()).input).unwrap();
        assert_eq!(
            input["plans"]["promise#0"]["not_before"],
            "2026-03-02 Monday 08:00"
        );
        assert!(input["plans"]["seed#0"]["not_before"].is_null());
        // Kite needs a quarter of an hour to get there.
        for (time, moved) in [("08:14", false), ("08:15", true)] {
            let Body::Wake(w) = answer(
                &s,
                &life,
                &wake(),
                json!({"tries":[attempt("20:00","21:00")],"comments":[],"plans":[{"move":"next","plan":"promise#0",
                    "next":{"days":0,"at":time,"what":"Walk.","place":"pier"}}]}),
            )
            .unwrap() else {
                panic!()
            };
            assert_eq!(w.plans.len(), usize::from(moved));
            let first = if moved { at(0, 8, 15) } else { at(0, 20, 0) };
            assert_eq!(w.tries[0].at, first);
        }
    }
}

#[test]
fn two_who_wake_together_can_move_their_step_on_the_first_day() {
    let mut s = promise();
    s.cast.iter_mut().for_each(|c| c.wakes = 450);
    let mut life = Life::start(&s);
    life.plans.get_mut("promise#0").unwrap().next = None;
    let Body::Wake(w) = answer(
        &s,
        &life,
        &wake(),
        json!({"tries":[],"comments":[],"plans":[{"move":"next","plan":"promise#0",
            "next":{"days":0,"at":"10:30","what":"Walk.","place":"pier"}}]}),
    )
    .unwrap() else {
        panic!()
    };
    assert_eq!(w.plans.len(), 1, "the other is awake at the same instant");
    assert_eq!(w.tries[0].at, at(0, 10, 30));
}

#[test]
fn a_step_due_at_the_moment_of_waking_is_kept() {
    let mut s = promise();
    s.promises[0].next.at = at(0, 7, 30);
    s.promises[0].next.place = "reed-home".into();
    let Body::Wake(w) = answer(
        &s,
        &Life::start(&s),
        &wake(),
        json!({"tries":[attempt("12:00","13:00")],"plans":[],"comments":[]}),
    )
    .unwrap() else {
        panic!()
    };
    let kept: Vec<_> = w.tries.iter().map(|a| (a.at, a.plan.as_deref())).collect();
    assert_eq!(
        kept,
        [(at(0, 7, 30), Some("promise#0")), (at(0, 12, 0), None)]
    );
}

#[test]
fn new_steps_use_visible_actions_and_count_only_new_plans() {
    let s = setting();
    let Body::Wake(w) = answer(&s,&Life::start(&s),&wake(),json!({"tries":[],"comments":[],"plans":[
        {"move":"new","purpose":"Later.","next":null},
        {"move":"new","purpose":"Private motive.","next":{"days":0,"at":"23:00","what":"Fold paper.","place":"pier"}}
    ]})).unwrap() else {panic!()};
    assert!(
        matches!(&w.tries[..],[a] if a.plan.as_deref()==Some("life/reed/0/wake#1") && a.what=="Fold paper." && a.until==at(0,23,30))
    );
}

#[test]
fn there_is_always_time_to_get_there() {
    let s = promise();
    let go = |place: &str, start: &str, end: &str| {
        let mut a = attempt(start, end);
        a["place"] = json!(place);
        a
    };
    let Body::Wake(w) = answer(
        &s,
        &Life::start(&s),
        &wake(),
        json!({"plans":[],"comments":[],"tries":[
            go("pier","07:31","09:30"), go("cafe","09:30","11:55"),
            go("cafe","13:00","14:00"), go("pier","14:00","14:10"), go("pier","15:00","16:00")
        ]}),
    )
    .unwrap() else {
        panic!()
    };
    let road = |a: &str, b: &str| s.travel(a, b);
    assert_eq!(
        (road("reed-home", "pier"), road("cafe", "pier")),
        (15 * MINUTE, 20 * MINUTE)
    );
    assert_eq!(
        w.tries
            .iter()
            .map(|a| (a.place.as_str(), a.at, a.until))
            .collect::<Vec<_>>(),
        [
            ("pier", at(0, 7, 45), at(0, 9, 30)),
            ("cafe", at(0, 9, 50), at(0, 11, 40)),
            // They leave the promise in time for what they planned after it.
            ("pier", at(0, 12, 0), at(0, 12, 40)),
            ("cafe", at(0, 13, 0), at(0, 14, 0)),
            // The way there would have eaten all of it.
            ("pier", at(0, 14, 20), at(0, 14, 30)),
            ("pier", at(0, 15, 0), at(0, 16, 0)),
        ]
    );
}

#[test]
fn midnight_is_inside_the_waking_day() {
    let mut s = setting();
    s.cast[3].sleeps = 90;
    let Body::Wake(w) = answer(
        &s,
        &Life::start(&s),
        &wake(),
        json!({
            "tries":[attempt("00:30","01:30"),attempt("23:30","00:30")],"plans":[],"comments":[]
        }),
    )
    .unwrap() else {
        panic!()
    };
    assert_eq!(
        w.tries.iter().map(|a| (a.at, a.until)).collect::<Vec<_>>(),
        [(at(0, 23, 30), at(1, 0, 30)), (at(1, 0, 30), at(1, 1, 30))]
    );
}

#[test]
fn bad_items_and_overlaps_leave_sorted_future_attempts() {
    let s = setting();
    let mut tries = vec![
        attempt("14:00", "15:00"),
        attempt("13:00", "14:30"),
        attempt("07:30", "08:00"),
        attempt("06:30", "07:00"),
        attempt("22:00", "23:31"),
        attempt("9:00", "10:00"),
        attempt("12:00", "13:00"),
        Value::Null,
    ];
    for (key, v) in [
        ("place", json!("nowhere")),
        ("with", json!(["ghost"])),
        ("with", json!(["moss"])),
        ("what", json!(" ")),
        ("what", json!("a\nb")),
        ("what", json!("é".repeat(1025))),
    ] {
        let mut bad = attempt("09:00", "10:00");
        bad[key] = v;
        tries.push(bad);
    }
    let Body::Wake(w) = answer(
        &s,
        &Life::start(&s),
        &wake(),
        json!({"tries":tries,"plans":[],"comments":[]}),
    )
    .unwrap() else {
        panic!()
    };
    assert_eq!(
        w.tries.iter().map(|a| a.at).collect::<Vec<_>>(),
        // What overlaps begins once the other is over.
        [at(0, 12, 0), at(0, 13, 0), at(0, 14, 30)]
    );
}

#[test]
fn no_usable_answer_retries() {
    let s = setting();
    for (due, v) in [
        (wake(), json!({"tries":[attempt("09:60","10:00")]})),
        (night(), json!({"summary":"\r"})),
    ] {
        assert_eq!(
            answer(&s, &Life::start(&s), &due, v),
            Err(WorkerError("no usable day answer".into()))
        );
    }
}

fn changed_day() -> (Setting, Life) {
    let s = promise();
    let w = answer(
        &s,
        &Life::start(&s),
        &wake(),
        json!({"tries":[attempt("16:00","17:00")],"plans":[],"comments":[]}),
    )
    .unwrap();
    let words = Body::In(In {
        source: "letter".into(),
        revision: 1,
        author: "visitor".into(),
        to: vec!["reed".into()],
        text: "Cancel today.".into(),
        at: at(0, 10, 0),
    });
    let life = fold(
        &s,
        &[
            (wake().key(), at(0, 7, 30), w),
            ("in/letter@1".into(), at(0, 10, 0), words),
        ],
    );
    (s, life)
}

#[test]
fn cancellation_drops_plan_and_its_attempt() {
    let (s, mut life) = changed_day();
    let input: Value = parse(&request(&s, &life, &rethink()).input).unwrap();
    assert_eq!(input["news"][0]["what"], "Cancel today.");
    assert_eq!(input["today"].as_array().unwrap().len(), 2);
    let body = answer(
        &s,
        &life,
        &rethink(),
        json!({"tries":[],"plans":[{"move":"drop","plan":"promise#0","why":"Cancelled."}]}),
    )
    .unwrap();
    life.apply(&s, &record(3, &rethink().key(), at(0, 10, 0), &body))
        .unwrap();
    assert_eq!(life.plans["promise#0"].state, PlanState::Dropped);
    assert!(life.days["reed"].tries.is_empty());
    assert!(!life.unweighed.contains_key("reed"));
}

#[test]
fn rethink_keeps_unmentioned_promise() {
    let (s, life) = changed_day();
    let Body::Rethink(r) = answer(&s, &life, &rethink(), json!({"tries":[],"plans":[]})).unwrap()
    else {
        panic!()
    };
    assert_eq!(r.about, [2]);
    assert_eq!(r.tries, life.days["reed"].tries[..1]);
    assert!(!r.gave_up);
}

#[test]
fn a_rethink_may_clear_the_day_but_garbage_may_not() {
    let (s, mut life) = changed_day();
    life.days
        .get_mut("reed")
        .unwrap()
        .tries
        .retain(|a| a.plan.is_none());
    assert_eq!(life.days["reed"].tries.len(), 1);
    let Body::Rethink(r) = answer(&s, &life, &rethink(), json!({"tries":[],"plans":[]})).unwrap()
    else {
        panic!()
    };
    assert!(r.tries.is_empty() && !r.gave_up);
    let bad = json!({"tries":[attempt("09:60","10:00")],"plans":[]});
    assert!(answer(&s, &life, &rethink(), bad).is_err());
}

#[test]
fn what_two_agreed_on_is_not_changed_by_one() {
    let s = promise();
    let mut life = Life::start(&s);
    let day = |life: &Life, change: &Value| {
        let v = json!({"tries":[attempt("20:00","21:00")],"plans":[change],"comments":[]});
        let Body::Wake(w) = answer(&s, life, &wake(), v).unwrap() else {
            panic!()
        };
        let kept = w
            .tries
            .iter()
            .any(|a| a.plan.as_deref() == Some("promise#0"));
        (w.plans.len(), kept)
    };
    let step = json!({"days":1,"at":"12:00","what":"Sweeps the floor.","place":"pier"});
    let next = json!({"move":"next","plan":"promise#0","next":step});
    let done = json!({"move":"done","plan":"promise#0"});
    let drop = json!({"move":"drop","plan":"promise#0","why":"Ill."});
    life.plans.get_mut("promise#0").unwrap().kept.push(1);
    assert_eq!(day(&life, &next), (0, true));
    assert_eq!(day(&life, &done), (0, true));
    assert_eq!(day(&life, &drop), (1, false));
    // Without a date still ahead there is nothing to break.
    let plan = life.plans.get_mut("promise#0").unwrap();
    plan.next.as_mut().unwrap().at = at(0, 7, 0);
    assert_eq!(day(&life, &next), (1, false));
    life.plans.get_mut("promise#0").unwrap().next = None;
    assert_eq!(day(&life, &next), (1, false));
    assert_eq!(day(&life, &done), (1, false));
}

#[test]
fn the_answer_can_name_only_plans_that_may_change() {
    let s = promise();
    let mut life = Life::start(&s);
    let ids = |life: &Life| {
        let run = request(&s, life, &wake());
        let schema: Value = parse(&run.shape.schema.0).unwrap();
        let moves = schema["properties"]["plans"]["items"]["anyOf"].as_array();
        for m in moves.unwrap() {
            let fields = m["properties"].as_object().unwrap();
            assert_eq!(fields.keys().min().unwrap(), "move", "it is written first");
        }
        let input: Value = parse(&run.input).unwrap();
        ["next", "done", "drop"].map(|kind| input["plan_moves"][kind].clone())
    };
    let (own, both) = (json!(["seed#0"]), json!(["promise#0", "seed#0"]));
    life.plans.get_mut("promise#0").unwrap().kept.push(1);
    assert_eq!(ids(&life), [own, json!([]), both.clone()]);
    life.plans.get_mut("promise#0").unwrap().next = None;
    assert_eq!(ids(&life), [both.clone(), json!(["promise#0"]), both]);
    life.plans.clear();
    assert_eq!(ids(&life), [json!([]), json!([]), json!([])]);
}

#[test]
fn plans_and_the_time_change_neither_the_schema_nor_the_front_of_the_input() {
    let s = promise();
    let quiet = Life::start(&s);
    let mut busy = quiet.clone();
    // A step to put into today's words, a kept one and one more plan.
    let plan = busy.plans.get_mut("promise#0").unwrap();
    plan.next.as_mut().unwrap().what = "Bring what we drew yesterday.".into();
    plan.worded = Some(MIDNIGHT - 10 * HOUR);
    let mut more = busy.plans["seed#0"].clone();
    more.kept.push(1);
    busy.plans.insert("seed#1".into(), more);
    let mut none = quiet.clone();
    none.plans.remove("seed#0");
    let later = Due::Wake {
        agent: "reed".into(),
        day: 0,
        at: at(0, 7, 45),
    };
    let first = request(&s, &quiet, &wake());
    let split = |run: &Private| {
        let (front, back) = run.input.split_once("\"plans\":").unwrap();
        (front.to_owned(), back.to_owned())
    };
    let (front, back) = split(&first);
    for field in ["only_you_know", "places", "known", "people", "remembered"] {
        assert!(front.contains(&format!("\"{field}\":")), "{field}");
    }
    assert!(!front.contains("\"now\":") && back.contains("\"now\":"));
    for (life, due) in [(&busy, wake()), (&none, wake()), (&quiet, later)] {
        let run = request(&s, life, &due);
        assert_ne!(run.input, first.input);
        assert_eq!(run.shape.schema.0, first.shape.schema.0);
        assert_eq!(split(&run).0, front);
    }
}

#[test]
fn a_plan_that_does_not_exist_costs_only_its_own_move() {
    let s = promise();
    let mut life = Life::start(&s);
    life.plans.get_mut("seed#0").unwrap().kept.push(1);
    let step = json!({"days":1,"at":"12:00","what":"Sweeps the floor.","place":"pier"});
    let v = json!({"tries":[attempt("20:00","21:00")],"comments":[],
        "reworded":[{"plan":"seed#9","what":"Sweeps."}],"plans":[
        {"move":"next","plan":"seed#9","next":step},
        {"move":"drop","plan":"","why":"Ill."},
        {"move":"done","plan":"seed#9"},
        {"move":"done","plan":"seed#0"},
        {"move":"drop","plan":"promise#0","why":"Ill."},
        {"move":"new","purpose":"Fold paper.","next":null}]});
    let shape: Value = parse(&request(&s, &life, &wake()).shape.schema.0).unwrap();
    assert!(jsonschema::is_valid(&shape, &v), "only the code refuses it");
    let Body::Wake(w) = answer(&s, &life, &wake(), v).unwrap() else {
        panic!()
    };
    assert!(
        matches!(&w.plans[..], [
            PlanMove::Drop { plan: dropped, .. },
            PlanMove::Done { plan: done },
            PlanMove::New { aim, .. },
        ] if dropped == "promise#0" && done == "seed#0" && aim == "Fold paper."),
        "{:?}",
        w.plans
    );
    assert!(matches!(&w.tries[..], [a] if a.at == at(0, 20, 0)));
}

#[test]
fn a_new_step_leaves_time_to_get_there() {
    let (s, mut life) = changed_day();
    life.plans.get_mut("promise#0").unwrap().next = None;
    // Ten o'clock at home.
    let way = s.travel("reed-home", "cafe") / MINUTE;
    for (minute, fits) in [(way - 1, false), (way, true)] {
        let when = format!("10:{minute:02}");
        let step = json!({"days":0,"at":when,"what":"Fold paper.","place":"cafe"});
        let plans = |change: Value| {
            let v = json!({"tries":[],"plans":[change]});
            let Body::Rethink(r) = answer(&s, &life, &rethink(), v).unwrap() else {
                panic!()
            };
            r.plans
        };
        let new = plans(json!({"move":"new","purpose":"Fold.","next":step}));
        assert!(matches!(&new[..], [PlanMove::New { next, .. }] if next.is_some() == fits));
        let moved = plans(json!({"move":"next","plan":"promise#0","next":step}));
        assert_eq!(moved.len(), usize::from(fits));
    }
}

/// Reed and Kite meet at noon. Another plan of the two has no date yet.
fn booked() -> (Setting, Life) {
    let mut s = promise();
    s.promises.push(s.promises[0].clone());
    s.cast.iter_mut().for_each(|c| c.wakes = 450);
    let mut life = Life::start(&s);
    life.plans.get_mut("promise#1").unwrap().next = None;
    (s, life)
}

#[test]
fn what_a_date_runs_into_is_not_lost() {
    // The date is at noon. How long it takes was never said.
    let (s, life) = booked();
    let day = |tries: Value| {
        let v = json!({"tries":tries,"plans":[],"comments":[]});
        let Body::Wake(w) = answer(&s, &life, &wake(), v).unwrap() else {
            panic!()
        };
        let span = |a: &Attempt| (a.plan.is_some(), a.at - at(0, 0, 0), a.until - at(0, 0, 0));
        w.tries.iter().map(span).collect::<Vec<_>>()
    };
    let span = |plan, from: Ms, to: Ms| (plan, from * MINUTE, to * MINUTE);
    let date = |to| span(true, 720, to);
    for (from, to, want) in [
        ("12:50", "15:00", vec![date(770), span(false, 770, 900)]),
        ("12:20", "12:40", vec![date(740), span(false, 740, 760)]),
        ("12:04", "12:40", vec![date(730), span(false, 730, 760)]),
        ("11:00", "12:20", vec![span(false, 660, 720), date(780)]),
        ("12:00", "13:00", vec![date(780)]),
        ("12:04", "12:09", vec![date(730), span(false, 730, 735)]),
    ] {
        let mut act = attempt(from, to);
        act["place"] = json!("pier");
        let got = day(json!([act]));
        assert_eq!(got, want, "{from} {to}");
    }
    // The date itself, listed once more, is no second thing to do.
    let mut same = attempt("12:00", "13:00");
    same["place"] = json!("pier");
    same["with"] = json!(["kite"]);
    assert_eq!(day(json!([same.clone()])), [date(780)]);
    same["with"] = json!([]);
    same["what"] = json!("Unroll the chart.");
    assert_eq!(day(json!([same])), [date(780)]);
}

#[test]
fn what_the_way_there_would_eat_begins_on_arrival() {
    let (s, life) = booked();
    let mut acts = [
        attempt("08:00", "08:30"),
        attempt("08:35", "08:45"),
        attempt("08:45", "09:30"),
    ];
    acts[1]["place"] = json!("pier");
    let v = json!({"tries":acts,"plans":[],"comments":[]});
    let Body::Wake(w) = answer(&s, &life, &wake(), v).unwrap() else {
        panic!()
    };
    let spans: Vec<_> = w
        .tries
        .iter()
        .map(|a| {
            (
                (a.at - at(0, 8, 0)) / MINUTE,
                (a.until - at(0, 8, 0)) / MINUTE,
            )
        })
        .collect();
    assert_eq!(spans[..3], [(0, 30), (50, 60), (80, 90)]);
}

#[test]
fn a_visit_delayed_by_travel_still_fits_before_closing() {
    let s = setting();
    let mut life = Life::start(&s);
    let mut pier = attempt("21:00", "21:30");
    pier["place"] = json!("pier");
    let v = json!({"tries":[pier, attempt("21:35", "21:55")], "plans":[], "comments":[]});
    let morning = answer(&s, &life, &wake(), v).unwrap();
    life.apply(&s, &record(1, &wake().key(), at(0, 7, 30), &morning))
        .unwrap();
    let t = at(0, 21, 0);
    let first = judge::tick(&s, &life, t);
    life.apply(&s, &record(2, "tick", t, &Body::Tick(first)))
        .unwrap();

    let arrival = at(0, 21, 50);
    let visit = &judge::tick(&s, &life, arrival).verdicts[0];
    assert_eq!(visit.result, Outcome::Went);
    assert_eq!(visit.attempt.until, at(0, 22, 0));
}

#[test]
fn no_step_is_set_over_another_date_or_into_sleep() {
    let (s, life) = booked();
    let moves = |plans: Value| {
        let v = json!({"tries":[attempt("08:00","08:30")],"plans":plans,"comments":[]});
        let Body::Wake(w) = answer(&s, &life, &wake(), v).unwrap() else {
            panic!()
        };
        let dropped = w.plans.iter().any(|m| matches!(m, PlanMove::Drop { .. }));
        assert!(w.tries.iter().any(|a| a.at == at(0, 12, 0)) || dropped);
        w.plans
    };
    let step = |time: &str| json!({"days":0,"at":time,"what":"Fold paper.","place":"pier"});
    // Reed sleeps at 23:30, Kite half an hour after midnight.
    for (time, fits) in [
        ("11:01", false),
        ("12:59", false),
        ("13:00", true),
        ("23:29", true),
    ] {
        let shared = moves(json!([{"move":"next","plan":"promise#1","next":step(time)}]));
        assert_eq!(shared.len(), usize::from(fits), "{time}");
        let own = moves(json!([{"move":"new","purpose":"Fold.","next":step(time)}]));
        assert!(
            matches!(&own[..], [PlanMove::New { next, .. }] if next.is_some() == fits),
            "{time}"
        );
    }
    assert!(moves(json!([{"move":"next","plan":"promise#1","next":step("23:30")}])).is_empty());
    // A step that cannot be does not take the new plan with it.
    let mut nowhere = step("15:00");
    nowhere["place"] = json!("atlantis");
    for bad in [step("07:30"), nowhere] {
        let new = moves(json!([{"move":"new","purpose":"Fold.","next":bad}]));
        assert!(matches!(&new[..], [PlanMove::New { next: None, .. }]));
    }
    // Two new steps in one answer keep apart as well.
    let two = moves(json!([
        {"move":"new","purpose":"Fold.","next":step("15:00")},
        {"move":"new","purpose":"Cut.","next":step("15:30")},
    ]));
    assert!(matches!(
        &two[..],
        [
            PlanMove::New { next: Some(_), .. },
            PlanMove::New { next: None, .. }
        ]
    ));
    // Dropping the first plan frees its hour, though it is written last.
    let freed = moves(json!([
        {"move":"next","plan":"promise#1","next":step("12:00")},
        {"move":"drop","plan":"promise#0","why":"Rain."},
    ]));
    assert_eq!(freed.len(), 2);
    // About one plan the first word counts.
    let twice = moves(json!([
        {"move":"next","plan":"promise#1","next":step("15:00")},
        {"move":"drop","plan":"promise#1","why":"Rain."},
    ]));
    assert!(matches!(&twice[..], [PlanMove::Next { .. }]));
    // Even when that word asked for a time that is taken.
    let refused = moves(json!([
        {"move":"next","plan":"promise#1","next":step("12:30")},
        {"move":"drop","plan":"promise#1","why":"Rain."},
    ]));
    assert!(refused.is_empty());
}

#[test]
fn a_step_is_kept_as_it_was_written_without_a_copied_note() {
    let (s, life) = booked();
    let leaning = "막을 오늘보다 1.5뼘 올린다. 앞줄에 앉아 본다.";
    for (days, note) in [
        (0, ""),
        (1, ""),
        (1, " (Written on 2026-03-01 Sunday 09:00.)"),
    ] {
        let step =
            json!({"days":days,"at":"15:00","what":format!("{leaning}{note}"),"place":"pier"});
        let v = json!({"tries":[],"plans":[{"move":"new","purpose":"Fold.","next":step}],"comments":[]});
        let Body::Wake(w) = answer(&s, &life, &wake(), v).unwrap() else {
            panic!()
        };
        let [PlanMove::New { next: Some(n), .. }] = &w.plans[..] else {
            panic!("{:?}", w.plans)
        };
        assert_eq!(n.what, leaning);
    }
}

#[test]
fn a_step_past_midnight_keeps_its_words_and_their_day() {
    let (mut s, mut life) = booked();
    s.cast.iter_mut().for_each(|c| c.sleeps = 90);
    let raw = "오늘 표를 읽는다.";
    let new = "어제 표를 읽는다.";
    let said = json!({"tries":[attempt("08:00","08:30")],"plans":[],"comments":[],"reworded":[{"plan":"promise#0","what":new}]});
    for (shared, time, what) in [
        (true, at(0, 23, 30), new),
        (true, at(1, 0, 30), raw),
        (false, at(1, 0, 30), raw),
    ] {
        let plan = life.plans.get_mut("promise#0").unwrap();
        if !shared {
            plan.agents = vec!["reed".into()];
        }
        plan.worded = Some(MIDNIGHT - 10 * HOUR);
        let step = plan.next.as_mut().unwrap();
        (step.at, step.what) = (time, raw.into());
        let body = answer(&s, &life, &wake(), said.clone()).unwrap();
        let mut after = life.clone();
        let row = record(after.seq + 1, "life/reed/0/wake", at(0, 7, 30), &body);
        after.apply(&s, &row).unwrap();
        let next = after.plans["promise#0"].coming(&s, time).unwrap();
        assert!(next.what.starts_with(what), "{shared} {time} {}", next.what);
        assert_eq!(next.what.contains("(Written on"), what == raw);
    }
}

#[test]
fn other_words_for_a_step_move_nothing() {
    let (s, mut life) = booked();
    let raw = "막을 오늘보다 반 뼘 올린다.";
    let new = "막을 어제보다 반 뼘 올린다.";
    let kite = Due::Wake {
        agent: "kite".into(),
        day: 0,
        at: at(0, 7, 30),
    };
    let put = |life: &mut Life, due: &Due, key: &str, body: &Body| {
        let row = record(life.seq + 1, key, at(0, 7, 30), body);
        life.apply(&s, &row).unwrap();
        assert!(matches!(due, Due::Wake { .. }));
    };
    let said = |plan: &str| json!({"tries":[],"plans":[],"comments":[],"reworded":[{"plan":plan,"what":new}]});
    let promised = life.plans["promise#0"].clone();
    let mut other = promised.clone();
    other.set = MIDNIGHT - 10 * HOUR;
    other.worded = Some(other.set);
    let step = other.next.as_mut().unwrap();
    step.at += 30 * MINUTE;
    step.what = raw.into();
    life.plans.get_mut("promise#0").unwrap().set = MIDNIGHT - HOUR;
    life.plans.insert("promise#1".into(), other);

    // The one already up holds the date that came first. New words for the other leave it there.
    let mut both = life.clone();
    let quiet = json!({"tries":[],"plans":[],"comments":[],"reworded":[]});
    let first = answer(&s, &both, &wake(), quiet).unwrap();
    put(&mut both, &wake(), "life/reed/0/wake", &first);
    let second = answer(&s, &both, &kite, said("promise#1")).unwrap();
    put(&mut both, &kite, "life/kite/0/wake", &second);
    let held: Vec<_> = both.days["reed"]
        .tries
        .iter()
        .map(|a| a.plan.as_deref())
        .collect();
    assert_eq!(held, [Some("promise#0")]);
    assert_eq!(both.plans["promise#1"].next.as_ref().unwrap().what, new);

    // One who wakes at the very time of the step words it for the one already on the way.
    let mut late = life.clone();
    late.plans.remove("promise#0");
    let quiet = json!({"tries":[],"plans":[],"comments":[],"reworded":[]});
    let first = answer(&s, &late, &wake(), quiet).unwrap();
    put(&mut late, &wake(), "life/reed/0/wake", &first);
    let Body::Wake(mut second) = answer(&s, &late, &kite, said("promise#1")).unwrap() else {
        panic!()
    };
    second.at = late.plans["promise#1"].next.as_ref().unwrap().at;
    put(&mut late, &kite, "life/kite/0/wake", &Body::Wake(second));
    let whats = ["reed", "kite"].map(|id| late.days[id].tries[0].what.as_str());
    assert_eq!(whats, [new, new]);

    // They were worded for a time that has been taken back since.
    let mut moved = life.clone();
    moved
        .plans
        .get_mut("promise#1")
        .unwrap()
        .next
        .as_mut()
        .unwrap()
        .at -= 2 * HOUR;
    moved.plans.remove("promise#0");
    life.plans.remove("promise#0");
    let body = answer(&s, &moved, &wake(), said("promise#1")).unwrap();
    put(&mut life, &wake(), "life/reed/0/wake", &body);
    let stands = promised.next.unwrap().at + 30 * MINUTE;
    let next = life.plans["promise#1"].next.as_ref().unwrap();
    assert_eq!((next.at, next.what.as_str()), (stands, raw));
    let day: Vec<_> = life.days["reed"]
        .tries
        .iter()
        .map(|a| (a.at, a.what.as_str()))
        .collect();
    assert_eq!(day, [(stands, raw)]);
}

#[test]
fn of_dates_that_come_back_the_day_holds_the_latest_agreed() {
    let (s, mut life) = booked();
    let mut later = life.plans["promise#0"].clone();
    later.next.as_mut().unwrap().at += 30 * MINUTE;
    later.set = 2;
    life.plans.get_mut("promise#0").unwrap().set = 1;
    let mut without = life.clone();
    without.plans.clear();
    life.plans.insert("promise#1".into(), later);
    // Written down while neither was there.
    let quiet = json!({"tries":[attempt("08:00","08:30")],"plans":[],"comments":[]});
    let body = answer(&s, &without, &wake(), quiet.clone()).unwrap();
    let row = record(life.seq + 1, "life/reed/0/wake", at(0, 7, 30), &body);
    let asked = answer(&s, &life, &wake(), quiet).unwrap();
    life.apply(&s, &row).unwrap();
    let Body::Wake(asked) = asked else { panic!() };
    let plans =
        |tries: &[Attempt]| -> Vec<_> { tries.iter().filter_map(|a| a.plan.clone()).collect() };
    assert_eq!(plans(&life.days["reed"].tries), ["promise#1"]);
    assert_eq!(plans(&life.days["reed"].tries), plans(&asked.tries));
}

#[test]
fn only_the_note_of_a_day_is_taken_out_of_a_step() {
    let s = setting();
    let label = "Read today's label (Written on paper) aloud.";
    assert_eq!(ask::undated(label), label);
    for inside in [
        "2026-03-02 Pier 10:00",
        "0000000000 shelf 08:00",
        "2026-13-02 Monday 10:00",
    ] {
        let label = format!("Read the label (Written on {inside}) aloud.");
        assert_eq!(ask::undated(&label), label);
    }
    let stamp = ask::dated(&s, "Now.".into(), MIDNIGHT);
    let stamp = stamp.strip_prefix("Now. ").unwrap();
    assert_eq!(ask::undated(stamp), "");
    assert_eq!(ask::undated(&format!("{stamp} Read it.")), "Read it.");
    assert_eq!(ask::undated(&format!("Read {stamp} it.")), "Read it.");
    let stuck = format!("Visit the green {stamp}house.");
    assert_eq!(ask::undated(&stuck), "Visit the green house.");
    assert_eq!(
        ask::undated(&format!("Read it {stamp}. Go.")),
        "Read it. Go."
    );
    let far = "Read today's chart. (Written on 10000-01-01 Saturday 07:30.)";
    assert_eq!(ask::undated(far), "Read today's chart.");
    let quoted = format!("Read {stamp}'Ada'.");
    assert_eq!(ask::undated(&quoted), "Read 'Ada'.");
    let told =
        |rest: &str| ask::as_told(&s, &format!("Keep today's chart {stamp}{rest}"), MIDNIGHT);
    assert_eq!(told(""), "Keep today's chart.");
    assert_eq!(told(": Rain."), "Keep today's chart: Rain.");
    let noted = ask::dated(&s, label.into(), MIDNIGHT);
    assert_ne!(noted, label);
    assert_eq!(ask::undated(&noted), label);
    // Nor does a new aim keep a note copied from another.
    let (s, life) = booked();
    let v = json!({"tries":[],"comments":[],"reworded":[],"plans":[{"move":"new","purpose":noted,"next":null}]});
    let Body::Wake(w) = answer(&s, &life, &wake(), v).unwrap() else {
        panic!()
    };
    assert!(matches!(&w.plans[..], [PlanMove::New { aim, .. }] if aim == label));
}

#[test]
fn a_shared_step_only_moves_its_day_words_to_its_day() {
    for (days, old, new, kept) in [
        (1, "막을 오늘보다 올린다.", "막을 어제보다 올린다.", true),
        (1, "오늘은 표를 읽는다.", "어제는 표를 읽는다.", true),
        (
            1,
            "내일이 지나기 전에 읽는다.",
            "오늘이 지나기 전에 읽는다.",
            true,
        ),
        (1, "오늘부터 사흘을 잰다.", "어제부터 사흘을 잰다.", true),
        (
            2,
            "Check it today.",
            "Check it the day before yesterday.",
            false,
        ),
        (1, "Check it today.", "Check it yesterday.", true),
        (1, "Today we draw.", "Yesterday we draw.", true),
        // Right as some of these are, none is worth the risk.
        (
            1,
            "오늘은 어제와 오늘 표시를 본다.",
            "어제는 그제와 어제 표시를 본다.",
            false,
        ),
        (2, "오늘은 내일을 그린다.", "그저께는 어제를 그린다.", false),
        (
            1,
            "Today read tomorrow's chart.",
            "Yesterday read today's chart.",
            false,
        ),
        (
            1,
            "오늘 ‘할 일’ 쪽지를 든다.",
            "어제 ‘할 일’ 쪽지를 든다.",
            false,
        ),
        (1, "Read tomorrow's chart.", "Read tomorrow's chart.", false),
        (
            1,
            "Read today's chart. It's Ada's.",
            "Read yesterday's chart. It's Ada's.",
            false,
        ),
        // A particle may be stuck to an English word too.
        (
            1,
            "오늘부터 tomorrow까지 표를 읽는다.",
            "어제부터 tomorrow까지 표를 읽는다.",
            false,
        ),
        (
            1,
            "오늘 표와 tonight의 표를 본다.",
            "어제 표와 tonight의 표를 본다.",
            false,
        ),
        // The new word would read as another.
        (1, "어제야 온 소포를 연다.", "그제야 온 소포를 연다.", false),
        // Another day, or anything but the day.
        (
            1,
            "Read today’s sign ‘Visitors’ entrance now’.",
            "Read yesterday’s sign ‘Visitors’ entrance now’.",
            false,
        ),
        (
            1,
            "Read tomorrow's chart.",
            "Read yesterday's chart.",
            false,
        ),
        (1, "내일의 표를 읽는다.", "어제의 표를 읽는다.", false),
        (2, "오늘 표를 읽는다.", "어제 표를 읽는다.", false),
        (0, "오늘 표를 읽는다.", "어제 표를 읽는다.", false),
        (
            1,
            "Compare today's Monday table with tomorrow's Tuesday table.",
            "Compare today's Monday table with today's Tuesday table.",
            false,
        ),
        (
            1,
            "오늘 월요일 표와 내일 화요일 표를 본다.",
            "어제 월요일 표와 내일 화요일 표를 본다.",
            false,
        ),
        (
            1,
            "오늘 ‘표’를 내일 표와 본다.",
            "어제 ‘표’를 내일 표와 본다.",
            false,
        ),
        (
            1,
            "Copy today's label'Open tomorrow'.",
            "Copy yesterday's label'Open today'.",
            false,
        ),
        (
            1,
            "Compare today's Monday chart with tonight's Monday chart.",
            "Compare yesterday's Monday chart with tonight's Monday chart.",
            false,
        ),
        (
            1,
            "오늘 월요일 기록과 어젯밤 일요일 기록을 본다.",
            "어제 월요일 기록과 어젯밤 일요일 기록을 본다.",
            false,
        ),
        (
            1,
            "Copy today's subject're: tomorrow' exactly.",
            "Copy yesterday's subject're: today' exactly.",
            false,
        ),
        (
            1,
            "Copy today's label's tomorrow' exactly.",
            "Copy yesterday's label's today' exactly.",
            false,
        ),
        (
            1,
            "오늘 정한 사흘 전시를 본다.",
            "어제 정한 나흘 전시를 본다.",
            false,
        ),
        (1, "오늘 잰 값을 본다.", "어제 유진이 잰 값을 본다.", false),
        (1, "오늘 잰 값을 본다.", "어제 잰 값을 본다. 몰래.", false),
        (1, "오늘 잰 값을 본다. 몰래.", "어제 잰 값을 본다.", false),
        (1, "오늘 적은 시각을 본다.", "적은 시각을 본다.", false),
        (1, "한 뼘 올린다.", "두 뼘 올린다.", false),
        (
            1,
            "Draw today's greenhouse.",
            "Draw yesterday's green house.",
            false,
        ),
        (
            1,
            "Pass today's mark now.",
            "Pass yesterday's mark then.",
            false,
        ),
        (1, "오늘날 종이를 본다.", "어제날 종이를 본다.", false),
        (1, "이따금 고개를 든다.", "어제금 고개를 든다.", false),
        (
            1,
            "오늘 표시 카드를 든다.",
            "어제 표시이따 카드를 든다.",
            false,
        ),
        (
            1,
            "Read today's card marked Today.",
            "Read yesterday's card marked Yesterday.",
            false,
        ),
        (1, "오늘은「오늘」을 쓴다.", "어제는「어제」을 쓴다.", false),
        (
            1,
            "오늘 받은 표에'today'를 쓴다.",
            "어제 받은 표에'yesterday'를 쓴다.",
            false,
        ),
        (
            1,
            "Read today's sign 'Visitors' entrance today'.",
            "Read yesterday's sign 'Visitors' entrance yesterday'.",
            false,
        ),
        (
            1,
            "Copy today's password [A B].",
            "Copy yesterday's password [A\tB].",
            false,
        ),
        (
            1,
            "Copy today's password [A B].",
            "Copy yesterday's password [A  B].",
            false,
        ),
        (
            1,
            "오늘내일 이틀의 표를 본다.",
            "어제내일 이틀의 표를 본다.",
            false,
        ),
        (
            1,
            "오늘부터내일까지 표를 본다.",
            "어제부터내일까지 표를 본다.",
            false,
        ),
        (1, "오늘 표를 읽는다.", "오늘 표를 읽는다.", false),
    ] {
        assert_eq!(ask::only_the_day_moved(old, new, days), kept, "{old} {new}");
    }
}

#[test]
fn a_step_worded_before_its_day_is_put_into_the_words_of_that_day() {
    let (s, mut life) = booked();
    let plan = life.plans.get_mut("promise#0").unwrap();
    plan.set = MIDNIGHT - 10 * HOUR;
    plan.worded = Some(plan.set);
    let old = plan.next.clone().unwrap();
    for plain in [
        "아까시나무를 그린다.",
        "이따금 고개를 든다.",
        "만조 조금 전에 본다.",
    ] {
        life.plans
            .get_mut("promise#0")
            .unwrap()
            .next
            .as_mut()
            .unwrap()
            .what = plain.into();
        assert!(!request(&s, &life, &wake()).input.contains("reword"));
    }
    let raw = "막을 오늘보다 반 뼘 올린다.";
    life.plans
        .get_mut("promise#0")
        .unwrap()
        .next
        .as_mut()
        .unwrap()
        .what = raw.into();
    let asked = request(&s, &life, &wake());
    let input: Value = serde_json::from_str(&asked.input).unwrap();
    assert_eq!(
        input["reword"],
        json!([{"plan":"promise#0","what":raw,"written":"2026-03-01 Sunday 14:00"}])
    );
    let schema: Value = parse(&asked.shape.schema.0).unwrap();
    let required = schema["required"].as_array().unwrap();
    assert!(required.contains(&json!("reworded")));
    let shown = &input["plans"]["promise#0"]["next"]["what"];
    assert_eq!(
        *shown,
        format!("{raw} (Written on 2026-03-01 Sunday 14:00.)")
    );

    let new = "막을 어제보다 반 뼘 올린다.";
    let morning = |reworded: Value| {
        let v = json!({"tries":[attempt("08:00","08:30")],"plans":[],"comments":[],"reworded":reworded});
        let body = answer(&s, &life, &wake(), v).unwrap();
        let mut life = life.clone();
        let row = record(life.seq + 1, "life/reed/0/wake", at(0, 7, 30), &body);
        life.apply(&s, &row).unwrap();
        let day = life.days["reed"].tries.iter().find(|a| a.plan.is_some());
        let day = day.unwrap().clone();
        assert_eq!(
            (day.at, &day.place, &day.with[..]),
            (old.at, &old.place, &["kite".to_owned()][..])
        );
        (day.what, life)
    };
    // Not answered, or for a plan that was not asked about, it stays as it was.
    for none in [
        json!([]),
        json!([{"plan":"promise#1","what":new}]),
        json!([{"plan":"promise#0","what":" "}]),
    ] {
        assert_eq!(morning(none).0, raw);
    }
    // Both of them read it, so nothing that only one knows can come in with the new words.
    for told in [
        "막을 어제보다 반 뼘 올린다. Hidden.",
        "막을 어제보다 두 뼘 올린다.",
    ] {
        let (what, life) = morning(json!([{"plan":"promise#0","what":told}]));
        assert_eq!(what, raw);
        assert_eq!(life.plans["promise#0"].next.as_ref().unwrap().what, raw);
    }
    let (what, life) = morning(json!([{"plan":"promise#0","what":new}]));
    assert_eq!(what, new);
    let plan = &life.plans["promise#0"];
    let next = plan.next.as_ref().unwrap();
    assert_eq!(
        (next.at, &next.place, next.what.as_str()),
        (old.at, &old.place, new)
    );
    assert_eq!(plan.set, MIDNIGHT - 10 * HOUR);
    // The other one wakes to the same words, is not asked again, and was told of no change.
    assert!(
        !life
            .known
            .get("kite")
            .is_some_and(|k| k.iter().any(|k| matches!(k.how, How::Heard { .. })))
    );
    let kite = Due::Wake {
        agent: "kite".into(),
        day: 0,
        at: at(0, 7, 30),
    };
    let asked = request(&s, &life, &kite).input;
    assert!(asked.contains(new) && !asked.contains("reword") && !asked.contains("Written on"));
}

#[test]
fn an_agreement_outweighs_an_own_step_when_the_day_begins() {
    let (s, mut life) = booked();
    let own = Next {
        at: at(0, 11, 45),
        ..s.promises[0].next.clone()
    };
    life.plans.get_mut("seed#0").unwrap().next = Some(own);
    for (which, set) in [("promise#0", 0), ("promise#1", 5)] {
        if set > 0 {
            let later = life.plans.get_mut(which).unwrap();
            later.next = Some(Next {
                at: at(0, 12, 30),
                ..s.promises[0].next.clone()
            });
            later.set = set;
        }
        let Body::Wake(w) = give_up(&s, &life, &wake()) else {
            panic!()
        };
        let [only] = &w.tries[..] else {
            panic!("{:?}", w.tries)
        };
        assert_eq!(only.plan.as_deref(), Some(which));
    }
}

#[test]
fn seeing_a_stranger_does_not_tell_who_they_are() {
    let mut s = setting();
    s.ties.clear();
    s.cast.iter_mut().find(|c| c.id == "kite").unwrap().name = "Maribel".into();
    let noon = at(0, 12, 0);
    let went = Verdict {
        agent: "reed".into(),
        attempt: Attempt {
            at: noon,
            until: noon + HOUR,
            place: "pier".into(),
            what: "Reads the gauge.".into(),
            with: vec![],
            plan: None,
        },
        result: Outcome::Went,
        missed: vec![],
    };
    let tick = Body::Tick(Tick {
        at: noon,
        verdicts: vec![went],
        sights: vec![Sight {
            place: "pier".into(),
            agents: vec!["kite".into(), "reed".into()],
        }],
        encounters: vec![],
    });
    let life = fold(&s, &[("tick".into(), noon, tick)]);
    assert_eq!(life.known["reed"][0].with, ["kite"]);
    let due = Due::Rethink {
        agent: "reed".into(),
        day: 0,
        at: noon + MINUTE,
        about: vec![1],
    };
    let run = request(&s, &life, &due);
    let input: Value = parse(&run.input).unwrap();
    assert_eq!(input["people"], json!([]));
    assert!(!run.input.contains("Maribel"));
}

#[test]
fn a_partner_who_only_nodded_has_no_name() {
    let mut s = promise();
    s.ties.clear();
    let mut life = Life::start(&s);
    let name = |life: &Life| {
        let input: Value = parse(&request(&s, life, &wake()).input).unwrap();
        let [other] = &input["people"].as_array().unwrap()[..] else {
            panic!("{input}")
        };
        assert_eq!(other["id"], "kite", "they may still be sought");
        other["name"].clone()
    };
    life.met.insert(("kite".into(), "reed".into()));
    assert_eq!(name(&life), Value::Null);
    // Having stood together is enough without any plan.
    life.plans.clear();
    life.chatted.insert("kite+reed".into(), MIDNIGHT);
    assert_eq!(name(&life), Value::Null);
    life.met.insert(("reed".into(), "kite".into()));
    assert_eq!(name(&life), "kite");
}

#[test]
fn giving_up_rethink_preserves_all_pending_attempts() {
    let (s, life) = changed_day();
    let Body::Rethink(r) = give_up(&s, &life, &rethink()) else {
        panic!()
    };
    assert!(r.gave_up);
    assert_eq!(r.tries, life.days["reed"].tries);
    assert_eq!(r.about, [2]);
}

#[test]
fn fallback_day_holds_only_promises_and_sleep_respects_minimum() {
    let s = promise();
    let life = Life::start(&s);
    let Body::Wake(w) = give_up(&s, &life, &wake()) else {
        panic!()
    };
    assert!(w.gave_up && w.plans.is_empty());
    let [kept] = &w.tries[..] else {
        panic!("{:?}", w.tries)
    };
    assert_eq!(kept.plan.as_deref(), Some("promise#0"));
    assert_eq!(w.until, at(0, 23, 30));
    for (late, expected) in [
        (at(1, 2, 30), at(1, 7, 30)),
        (at(1, 2, 30) + 1, at(2, 7, 30)),
    ] {
        let Body::Sleep(b) = give_up(
            &s,
            &life,
            &Due::Sleep {
                agent: "reed".into(),
                day: 0,
                at: late,
            },
        ) else {
            panic!()
        };
        assert_eq!(b.next_wake, expected);
        assert!(b.summary.is_none() && b.post.is_none() && b.went.is_empty());
    }
}

#[test]
fn whoever_thinks_again_on_the_way_goes_on_or_turns_round() {
    let (s, mut life) = changed_day();
    // It is ten. They left for the pier five minutes ago.
    life.days.get_mut("reed").unwrap().tries = vec![Attempt {
        at: at(0, 10, 10),
        until: at(0, 10, 40),
        place: "pier".into(),
        what: "Draw.".into(),
        with: vec![],
        plan: None,
    }];
    let input: Value = parse(&request(&s, &life, &rethink()).input).unwrap();
    assert_eq!(input["here"], "reed-home");
    assert_eq!(input["free_from"], "2026-03-02 Monday 10:05");
    assert_eq!(
        input["on_the_way"],
        json!({"to":"pier","there":"2026-03-02 Monday 10:10"})
    );
    // Called off in the very minute they get there, all of the way back is still before them.
    let mut there = life.clone();
    let tries = &mut there.days.get_mut("reed").unwrap().tries;
    (tries[0].at, tries[0].until) = (at(0, 10, 0), at(0, 10, 30));
    let v = json!({"tries":[],"plans":[]});
    let body = answer(&s, &there, &rethink(), v).unwrap();
    there
        .apply(&s, &record(3, &rethink().key(), at(0, 10, 0), &body))
        .unwrap();
    assert_eq!(there.stays["reed"].back_at, at(0, 10, 15));
    let cafe = 5 + s.travel("reed-home", "cafe") / MINUTE;
    for (place, start, begins) in [
        ("pier", "10:10", 10),
        ("pier", "10:03", 10),
        ("pier", "10:12", 12),
        ("pier", "10:22", 22),
        ("pier", "10:50", 50),
        ("reed-home", "10:02", 5),
        ("cafe", "10:15", cafe),
    ] {
        let mut act = attempt(start, "11:30");
        act["place"] = json!(place);
        let v = json!({"tries":[act],"plans":[]});
        let body = answer(&s, &life, &rethink(), v).unwrap();
        let mut life = life.clone();
        life.apply(&s, &record(3, &rethink().key(), at(0, 10, 0), &body))
            .unwrap();
        let first = life.days["reed"].tries[0].clone();
        assert_eq!(first.at, at(0, 10, begins), "{place} {start}");
        let ticked = judge::tick(&s, &life, first.at);
        assert_eq!(ticked.verdicts[0].result, Outcome::Went, "{place} {start}");
    }
}

#[test]
fn whoever_left_early_for_a_date_may_go_there_for_something_else() {
    let (s, mut life) = changed_day();
    // They broke off what they do until ten past ten and left for the pier at five to ten.
    let date = life
        .plans
        .get_mut("promise#0")
        .unwrap()
        .next
        .as_mut()
        .unwrap();
    (date.at, date.place) = (at(0, 10, 10), "pier".into());
    let stay = life.stays.get_mut("reed").unwrap();
    stay.busy_until = at(0, 10, 10);
    life.days.get_mut("reed").unwrap().tries = vec![Attempt {
        at: at(0, 10, 10),
        until: at(0, 10, 40),
        place: "pier".into(),
        what: "Draw.".into(),
        with: vec!["kite".into()],
        plan: Some("promise#0".into()),
    }];
    let drop = json!({"move":"drop","plan":"promise#0","why":"Alone."});
    let mut act = attempt("10:10", "10:40");
    act["place"] = json!("pier");
    let step = json!({"days":0,"at":"10:10","what":"Fold paper.","place":"pier"});
    let new = json!({"move":"new","purpose":"Fold.","next":step});
    for v in [
        json!({"tries":[act],"plans":[drop]}),
        json!({"tries":[],"plans":[drop, new]}),
    ] {
        let body = answer(&s, &life, &rethink(), v.clone()).unwrap();
        let mut life = life.clone();
        life.apply(&s, &record(3, &rethink().key(), at(0, 10, 0), &body))
            .unwrap();
        assert_eq!(life.days["reed"].tries[0].at, at(0, 10, 10), "{v}");
        let ticked = judge::tick(&s, &life, at(0, 10, 10));
        let reed = ticked.verdicts.iter().find(|v| v.agent == "reed").unwrap();
        assert_eq!(reed.result, Outcome::Went, "{v}");
    }
}

#[test]
fn putting_a_trip_off_forgets_nothing_of_the_way_already_gone() {
    let (s, mut life) = changed_day();
    life.days.get_mut("reed").unwrap().tries = vec![Attempt {
        at: at(0, 10, 1),
        until: at(0, 10, 40),
        place: "pier".into(),
        what: "Draw.".into(),
        with: vec![],
        plan: None,
    }];
    // Fourteen of the fifteen minutes are behind them. They slow down, then give it up.
    let again = |life: &mut Life, minute: u64, tries: Vec<Attempt>| {
        let body = Body::Rethink(Rethink {
            agent: "reed".into(),
            day: 0,
            at: at(0, 10, minute),
            about: vec![],
            tries,
            plans: vec![],
            gave_up: false,
        });
        let key = format!("again/{minute}");
        life.apply(&s, &record(life.seq + 1, &key, at(0, 10, minute), &body))
            .unwrap();
    };
    let mut later = life.days["reed"].tries.clone();
    later[0].at = at(0, 10, 10);
    again(&mut life, 0, later);
    let arrives = judge::tick(&s, &life, at(0, 10, 10));
    assert_eq!(arrives.verdicts[0].result, Outcome::Went);
    again(&mut life, 3, vec![]);
    // No more than the whole way.
    assert_eq!(life.stays["reed"].back_at, at(0, 10, 18));
}
