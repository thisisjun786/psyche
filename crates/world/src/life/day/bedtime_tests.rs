// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::life::support::*;
use psys_outlets::Json;

fn bedtime() -> Due {
    Due::Sleep {
        agent: "reed".into(),
        day: 0,
        at: at(0, 23, 30),
    }
}

fn side(id: &str, told: &[&str]) -> Side {
    Side {
        agent: id.into(),
        spoke: None,
        took: None,
        told: told.iter().map(|s| s.to_string()).collect(),
        heard: vec![],
        matters: vec![],
    }
}

fn close(hour: u64, told: &[&str]) -> Body {
    Body::Close(Close {
        meeting: format!("meet/{}/kite+reed", at(0, hour, 0)),
        at: at(0, hour, 0),
        until: at(0, hour, 20),
        ending: Ending::Left,
        what: Some("Compared notes.".into()),
        agreed: vec![],
        sides: vec![side("kite", &["Hidden story."]), side("reed", told)],
        proposed: vec![],
        joined: vec![],
    })
}

fn tick(hour: u64, result: Outcome) -> Body {
    let at = at(0, hour, 0);
    let went = result == Outcome::Went;
    let attempt = Attempt {
        at,
        until: at + HOUR,
        place: "pier".into(),
        what: "Wait by the rail.".into(),
        with: vec!["kite".into()],
        plan: None,
    };
    let sights = if went {
        vec![Sight {
            place: "pier".into(),
            agents: vec!["reed".into(), "fern".into()],
        }]
    } else {
        vec![]
    };
    Body::Tick(Tick {
        at,
        verdicts: vec![Verdict {
            agent: "reed".into(),
            attempt,
            result,
            missed: if went { vec!["kite".into()] } else { vec![] },
        }],
        sights,
        encounters: vec![],
    })
}

fn events(s: &Setting) -> Life {
    let due = Due::Wake {
        agent: "reed".into(),
        day: 0,
        at: at(0, 7, 30),
    };
    let chat = Body::Chat(Chat {
        meeting: "meet/1/fern+reed".into(),
        at: at(0, 11, 0),
        until: at(0, 11, 5),
        encounter: Encounter {
            place: "pier".into(),
            agents: ["fern".into(), "reed".into()],
            why: Meaning::Everyday,
            sought_by: None,
            joined: vec![],
        },
        what: Some("Discussed the fog.".into()),
    });
    fold(
        s,
        &[
            ("old/close".into(), MIDNIGHT, close(0, &["Yesterday."])),
            (due.key(), at(0, 7, 30), give_up(s, &Life::start(s), &due)),
            ("tick/3".into(), at(0, 9, 0), tick(9, Outcome::Closed)),
            ("tick/4".into(), at(0, 10, 0), tick(10, Outcome::Went)),
            ("meet/1/fern+reed/chat".into(), at(0, 11, 0), chat),
            (
                "first/close".into(),
                at(0, 13, 0),
                close(13, &["I failed.", "I left early."]),
            ),
            (
                "last/close".into(),
                at(0, 17, 0),
                close(17, &["I came back."]),
            ),
        ],
    )
}

#[test]
fn whoever_has_an_early_date_gets_up_in_time_to_be_there() {
    let mut s = setting();
    let reed = s.cast.iter().find(|c| c.id == "reed").unwrap().clone();
    let way = s.travel(&reed.home, "pier");
    assert!(way > 0);
    let early = at(1, 7, 30);
    s.promises = vec![Promise {
        agents: vec!["reed".into(), "kite".into()],
        aim: "Read the gauge.".into(),
        next: Next {
            at: early,
            place: "pier".into(),
            what: "Read the gauge.".into(),
        },
        since: MIDNIGHT,
    }];
    let life = events(&s);
    let rises = |s: &Setting, life: &Life| {
        let Body::Sleep(sleep) = give_up(s, life, &bedtime()) else {
            panic!("expected a night");
        };
        sleep.next_wake
    };
    assert_eq!(rises(&s, &life), early - way);

    // They are there on time.
    let mut morning = life.clone();
    let day = morning.days.get_mut("reed").unwrap();
    (day.awake, day.day, day.until) = (false, 1, early - way);
    let due = Due::Wake {
        agent: "reed".into(),
        day: 1,
        at: early - way,
    };
    let Body::Wake(wake) = give_up(&s, &morning, &due) else {
        panic!("expected a morning");
    };
    assert_eq!(wake.tries[0].at, early);

    let with = |change: &dyn Fn(&mut Plan)| {
        let mut life = life.clone();
        change(life.plans.get_mut("promise#0").unwrap());
        rises(&s, &life)
    };
    // Nothing else moves the usual hour: a later date, one given up, or somebody else's.
    assert_eq!(with(&|p| p.next.as_mut().unwrap().at = at(1, 12, 0)), early);
    assert_eq!(with(&|p| p.state = PlanState::Dropped), early);
    assert_eq!(with(&|p| p.agents = vec!["kite".into()]), early);
    // Nobody gets up before they have slept enough.
    let mut long = s.clone();
    long.rules.min_sleep_ms = early - at(0, 23, 30) - way / 2;
    assert_eq!(rises(&long, &life), early - way / 2);
}

#[test]
fn bedtime_preserves_only_what_the_speaker_told_others() {
    let s = setting();
    let run = ask(&s, &events(&s), &bedtime(), &minds()).unwrap().first;
    let input: Value = parse(&run.input).unwrap();
    assert_eq!(
        input["told"],
        json!(["I failed.", "I left early.", "I came back."])
    );
    assert_eq!(input["meetings"][0]["what"], "Discussed the fog.");
    assert_eq!(input["meetings"][1]["what"], "Compared notes.");
    assert!(input["meetings"][1].get("felt").is_none());
    assert!(!run.input.contains("Hidden story."));
}

#[test]
fn bedtime_distinguishes_failed_visits_present_and_missed_people() {
    let s = setting();
    let run = ask(&s, &events(&s), &bedtime(), &minds()).unwrap().first;
    let input: Value = parse(&run.input).unwrap();
    assert_eq!(input["ticks"][0]["result"], "closed");
    assert_eq!(
        input["ticks"][1],
        json!({"tick":4,"at":"2026-03-02 Monday 10:00","place":"pier","what":"Wait by the rail.",
        "result":"went","present":["fern"],"missed":["kite"]})
    );
}

#[test]
fn bedtime_shows_the_last_three_posts_of_ones_own() {
    let s = setting();
    let mut life = events(&s);
    for (seq, author) in [
        (1, "reed"),
        (2, "reed"),
        (3, "kite"),
        (4, "reed"),
        (5, "reed"),
    ] {
        let post = Post {
            author: author.into(),
            text: format!("Fog {seq}."),
            at: at(0, 1, seq),
            source: None,
            comments: vec![],
            read_by: BTreeSet::new(),
        };
        life.posts.insert(seq, post);
    }
    let run = ask(&s, &life, &bedtime(), &minds()).unwrap().first;
    let input: Value = parse(&run.input).unwrap();
    let post =
        |n: u64| json!({"at":format!("2026-03-02 Monday 01:0{n}"),"text":format!("Fog {n}.")});
    assert_eq!(input["posted"], json!([post(2), post(4), post(5)]));
}

fn reflect(v: Value) -> Sleep {
    let s = setting();
    let l = events(&s);
    let run = ask(&s, &l, &bedtime(), &minds()).unwrap().first;
    let Body::Sleep(sleep) = read(
        &s,
        &l,
        &bedtime(),
        &[Asked {
            run: &run,
            answer: &Json(v.to_string()),
        }],
    )
    .unwrap() else {
        panic!()
    };
    sleep
}

#[test]
fn only_one_result_per_successful_tick_survives() {
    let sleep = reflect(json!({
        "went":[{"tick":3,"text":"Impossible."},{"tick":4,"text":" "},{"tick":4,"text":"Cold hands."},
            {"tick":4,"text":"Duplicate."},{"tick":5,"text":"Chat."},{"tick":99,"text":"Invented."}],
        "summary":"Still waiting.","post":"Fog again.","matters":[]
    }));
    assert_eq!(
        sleep.went,
        [Went {
            tick: 4,
            text: "Cold hands.".into()
        }]
    );
    assert_eq!(sleep.summary.as_deref(), Some("Still waiting."));
    assert_eq!(sleep.post.as_deref(), Some("Fog again."));
    assert_eq!(sleep.next_wake, at(1, 7, 30));
}

#[test]
fn a_missed_visit_can_leave_an_open_question_without_rating_the_relationship() {
    let sleep = reflect(json!({"went":[],"summary":"Long day.","post":null,
        "shifts":[{"toward":"kite","way":"cooler","because":[4],"note":"No sign of Kite."},
            {"toward":"kite","way":"closer","because":[999],"note":"Rumor."}],
        "matters":{"held":[{"matter":"unknown","over":true}],
            "new":[{"toward":"kite","text":"Why the silence?"}]}
    }));
    assert!(json!(sleep).get("shifts").is_none());
    assert_eq!(
        sleep.matters,
        [MatterMove::Open {
            toward: "kite".into(),
            text: "Why the silence?".into()
        }]
    );
    assert!(sleep.post.is_none());
}

#[test]
fn next_waking_sees_recent_activity() {
    let s = setting();
    let mut l = events(&s);
    let sleep = reflect(
        json!({"went":[{"tick":4,"text":"My hands got cold."}],"summary":"Windy.","post":null,"matters":[]}),
    );
    l.apply(
        &s,
        &record(8, &bedtime().key(), sleep.at, &Body::Sleep(sleep)),
    )
    .unwrap();
    let due = Due::Wake {
        agent: "reed".into(),
        day: 1,
        at: at(1, 7, 30),
    };
    let input: Value = parse(&ask(&s, &l, &due, &minds()).unwrap().first.input).unwrap();
    assert!(
        items(&input["known"], "recent")
            .iter()
            .any(|v| v["what"] == "My hands got cold.")
    );
    assert!(input["aim"].is_null());
}

#[test]
fn a_night_reports_what_happened_without_rating_a_relationship() {
    let s = setting();
    let life = events(&s);
    let run = ask(&s, &life, &bedtime(), &minds()).unwrap().first;
    let shape: Value = parse(&run.shape.schema.0).unwrap();
    assert!(shape["properties"].get("shifts").is_none());
    assert!(!run.instructions.contains("If a relationship shifted"));
}
