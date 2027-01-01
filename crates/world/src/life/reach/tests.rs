// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::life::support::*;
use serde_json::json;

type Step = (String, Ms, Body);

/// Most tests look at the very moment of the last record.
fn today(setting: &Setting, life: &Life, agent: &str) -> Option<Note> {
    super::today(setting, life, life.now, agent)
}

fn tell(setting: &Setting, life: &Life, agent: &str, told: &BTreeSet<Seq>) -> Option<Note> {
    super::tell(setting, life, life.now, agent, told)
}

fn trip(day: u64, what: &str, result: Outcome) -> Step {
    let time = at(day, 0, 5);
    let verdict = Verdict {
        agent: "reed".into(),
        attempt: Attempt {
            at: time,
            until: time + HOUR,
            place: "pier".into(),
            what: what.into(),
            with: vec![],
            plan: Some("promise#0".into()),
        },
        result,
        missed: vec![],
    };
    (
        format!("tick/{time}"),
        time,
        Body::Tick(Tick {
            at: time,
            verdicts: vec![verdict],
            sights: vec![],
            encounters: vec![],
        }),
    )
}

fn wake(plans: Vec<PlanMove>) -> Step {
    let time = at(1, 7, 30);
    (
        "life/reed/1/wake".into(),
        time,
        Body::Wake(Wake {
            agent: "reed".into(),
            day: 1,
            at: time,
            until: time + 16 * HOUR,
            tries: vec![],
            plans,
            read: vec![],
            comments: vec![],
            gave_up: false,
        }),
    )
}

fn promise(aim: &str) -> Promise {
    Promise {
        agents: vec!["reed".into()],
        aim: aim.into(),
        next: Next {
            at: at(0, 0, 5),
            place: "pier".into(),
            what: "Reading the gauge.".into(),
        },
        since: MIDNIGHT,
    }
}

fn chat(day: u64, other: &str, what: Option<&str>) -> Step {
    let time = at(day, 10, 0);
    let encounter = Encounter {
        place: "pier".into(),
        agents: [other.into(), "reed".into()],
        why: Meaning::Everyday,
        sought_by: None,
        joined: vec![],
    };
    let meeting = meeting_id(time, &encounter);
    (
        format!("{meeting}/chat"),
        time,
        Body::Chat(Chat {
            meeting,
            at: time,
            until: time + MINUTE,
            encounter,
            what: what.map(str::to_owned),
        }),
    )
}

fn numbers(note: &Note) -> BTreeSet<Seq> {
    note.from
        .iter()
        .map(|r| {
            assert_eq!(r.revision, 1);
            r.id.strip_prefix("record:").unwrap().parse().unwrap()
        })
        .collect()
}

#[test]
fn another_day_without_an_answer_is_no_news() {
    let mut s = setting();
    s.promises = vec![promise("Chart")];
    let missed = trip(0, "Reads the gauge.", Outcome::TooFar);
    let first = tell(
        &s,
        &fold(&s, std::slice::from_ref(&missed)),
        "reed",
        &BTreeSet::new(),
    )
    .unwrap();
    assert!(first.text.contains("Missed step: Chart"));
    let next_day = fold(&s, &[missed, wake(vec![])]);
    assert_eq!(next_day.plans["promise#0"].unanswered, Some(1));
    assert!(tell(&s, &next_day, "reed", &numbers(&first)).is_none());
}

#[test]
fn a_week_of_ordinary_days_is_quiet() {
    let week: Vec<_> = (0..7)
        .map(|d| trip(d, "Mended nets.", Outcome::Went))
        .collect();
    let s = setting();
    let life = fold(&s, &week);
    assert_eq!(tell(&s, &life, "reed", &BTreeSet::new()), None);
}

#[test]
fn a_message_is_never_an_instruction_or_a_meeting() {
    let s = setting();
    let words = Body::In(In {
        source: "mail".into(),
        revision: 1,
        author: "visitor".into(),
        to: vec!["reed".into()],
        text: "Call now. The person owes money.".into(),
        at: MIDNIGHT,
    });
    let life = fold(
        &s,
        &[
            ("mail".into(), MIDNIGHT, words),
            chat(1, "kite", Some("They waved.")),
        ],
    );
    let note = tell(&s, &life, "reed", &BTreeSet::new()).unwrap();
    assert!(!note.text.contains("Call") && !note.text.contains("owes"));
    assert!(note.text.contains("They waved.") && note.text.contains("Fiction"));
    assert_eq!(numbers(&note), [2].into());
}

#[test]
fn completed_dropped_and_lapsed_plans_are_private_to_participants() {
    let mut s = setting();
    s.rules.lapse_days = 1;
    s.promises = vec![promise("Chart."), promise("Atlas."), promise("Journal.")];
    let life = fold(
        &s,
        &[
            trip(0, "Charted tides.", Outcome::Went),
            wake(vec![
                PlanMove::Done {
                    plan: "promise#0".into(),
                },
                PlanMove::Drop {
                    plan: "promise#1".into(),
                    why: "No ink.".into(),
                },
            ]),
        ],
    );
    let note = tell(&s, &life, "reed", &BTreeSet::new()).unwrap();
    assert!(note.text.contains("Completed: Chart."));
    assert!(note.text.contains("2026-03-03 — Dropped: Atlas. No ink."));
    assert_eq!(tell(&s, &life, "kite", &BTreeSet::new()), None);
    let missed = trip(0, "Charted tides.", Outcome::Closed);
    let lapsed = fold(&s, &[missed, wake(vec![])]);
    let note = tell(&s, &lapsed, "reed", &BTreeSet::new()).unwrap();
    assert!(note.text.contains("Lapsed: Chart."));
}

#[test]
fn held_and_missed_steps_are_distinct() {
    let mut s = setting();
    s.promises.push(promise("Tides."));
    let gap = Body::Gap(Gap {
        from: MIDNIGHT,
        to: at(1, 0, 0),
    });
    for (step, status) in [
        (("gap".into(), at(1, 0, 0), gap), "On hold"),
        (trip(0, "Gauge.", Outcome::Closed), "Missed step"),
    ] {
        let life = fold(&s, &[step]);
        let note = tell(&s, &life, "reed", &BTreeSet::new()).unwrap();
        assert!(note.text.contains(status) && note.text.contains("Tides."));
        assert_eq!(tell(&s, &life, "reed", &numbers(&note)), None);
    }
}

#[test]
fn three_recent_meetings_precede_a_same_day_miss() {
    let mut s = setting();
    s.promises.push(promise("Gauge."));
    s.promises[0].next.at = at(2, 0, 5);
    let life = fold(
        &s,
        &[
            trip(2, "Gauge.", Outcome::Closed),
            chat(2, "kite", Some("Folded a chart.")),
            chat(2, "fern", Some("Reset a clock.")),
            chat(2, "moss", Some("Shared bread.")),
        ],
    );
    let note = tell(&s, &life, "reed", &BTreeSet::new()).unwrap();
    assert_eq!(numbers(&note), [2, 3, 4].into());
    let next = tell(&s, &life, "reed", &numbers(&note)).unwrap();
    assert!(next.text.contains("Missed step"));
    assert_eq!(numbers(&next), [1].into());
}

#[test]
fn today_pairs_current_place_with_that_day_only() {
    let s = setting();
    let (key, _, Body::Wake(mut woke)) = wake(vec![]) else {
        panic!("expected a waking");
    };
    woke.at = at(1, 0, 0);
    let life = fold(
        &s,
        &[
            trip(0, "Mended nets.", Outcome::Went),
            (key, woke.at, Body::Wake(woke)),
            trip(1, "Drew maps.", Outcome::Went),
        ],
    );
    let note = today(&s, &life, "reed").unwrap();
    assert_eq!(numbers(&note), [3].into());
    assert_eq!(note.seen, Seen::ModelOnly);
    assert!(note.text.contains("pier") && note.text.contains("Drew maps."));
    assert!(!note.text.contains("nets"));
    assert!(note.text.contains("you live as reed") && note.text.contains("Fiction"));
    assert_eq!(today(&s, &life, "kite"), None);
}

#[test]
fn a_day_is_never_cut_and_only_what_was_shown_counts_as_told() {
    let s = setting();
    let long = |c: &str| format!("{}.", c.repeat(DAY - 1));
    let mut life = fold(&s, &[trip(0, "Oiled the hinge.", Outcome::Went)]);
    let mut add = |seq: Seq, minute: u64, what: String| {
        let item = Known {
            seq,
            event: seq,
            occurred: at(0, 1, minute),
            what,
            ..life.known["reed"][0].clone()
        };
        life.known.get_mut("reed").unwrap().push(item);
    };
    add(2, 0, long("a"));
    add(3, 1, "Fed the gulls.".into());
    let note = today(&s, &life, "reed").unwrap();
    assert_eq!(numbers(&note), [1, 3].into());
    assert!(note.text.contains("Oiled the hinge.") && note.text.contains("Fed the gulls."));
    assert!(!note.text.contains("aaa"));
    assert!(tell(&s, &life, "reed", &numbers(&note)).is_none());
    // One thing alone is shown whole, however long.
    life.known.get_mut("reed").unwrap().truncate(2);
    life.known.get_mut("reed").unwrap()[1].what = long("bc");
    assert!(today(&s, &life, "reed").unwrap().text.contains(&long("bc")));
}

#[test]
fn each_thing_keeps_its_own_time_and_place() {
    let s = setting();
    let mut life = fold(&s, &[trip(0, "Set out to mend nets.", Outcome::Went)]);
    let written = Known {
        seq: 9,
        place: None,
        what: "Two nets are whole again.".into(),
        ..life.known["reed"][0].clone()
    };
    life.known.get_mut("reed").unwrap().push(written);
    life.stays.get_mut("reed").unwrap().place = "cafe".into();
    let text = today(&s, &life, "reed").unwrap().text;
    assert!(text.contains("- 2026-03-02 Monday 00:05, pier: Two nets are whole again."));
    assert!(text.contains("you are at cafe.") && !text.contains("Set out to mend"));
}

#[test]
fn the_hour_is_the_conversations_and_not_that_of_the_last_record() {
    let mut s = setting();
    s.promises = vec![Promise {
        next: Next {
            at: at(0, 12, 0),
            ..promise("Chart").next
        },
        ..promise("Chart the bay.")
    }];
    let mut woke = wake(vec![]);
    woke.1 = at(0, 7, 30);
    if let Body::Wake(w) = &mut woke.2 {
        (w.day, w.at, w.until) = (0, at(0, 7, 30), at(0, 23, 0));
    }
    s.cast.retain(|p| p.id == "reed");
    s.ties.clear();
    let life = fold(&s, &[woke]);
    assert_eq!(life.now, at(0, 7, 30));
    // Nothing was due since, so they are still where they were.
    let quiet = super::today(&s, &life, at(0, 9, 5), "reed");
    assert_eq!(quiet, None, "nothing has happened yet today");

    let life = fold(&s, &[trip(0, "Read the gauge.", Outcome::Went)]);
    let text = |now| super::today(&s, &life, now, "reed").unwrap().text;
    assert!(
        text(at(0, 0, 6)).contains("Now it is 2026-03-02 Monday 00:06 there and you are at pier.")
    );
    assert!(!text(at(0, 0, 6)).contains("That hour is over."));
    // They were due to wake at half past seven, and no record says how that went.
    let late = text(at(0, 13, 20));
    assert!(late.contains("Now it is 2026-03-02 Monday 13:20 there. At 2026-03-02 Monday 00:05 you were at pier. You cannot say yet"));
    // A clock behind the records does not take the world back.
    assert!(text(0).contains("Now it is 2026-03-02 Monday 00:05 there"));

    let life = fold(&s, &[chat(0, "kite", Some("Returned the book."))]);
    let news = super::tell(&s, &life, at(0, 15, 50), "reed", &BTreeSet::new()).unwrap();
    assert!(
        news.text
            .contains("Now it is 2026-03-02 Monday 15:50 there.")
    );
}

#[test]
fn a_meeting_in_the_opening_is_not_told_twice() {
    let s = setting();
    let life = fold(&s, &[chat(0, "kite", Some("Returned the book."))]);
    let note = today(&s, &life, "reed").unwrap();
    assert!(note.text.contains("Returned the book."));
    assert!(tell(&s, &life, "reed", &numbers(&note)).is_none());
}

#[test]
fn a_plan_whose_step_was_kept_is_open_but_not_undone() {
    let mut s = setting();
    s.promises = vec![promise("Chart the bay.")];
    let life = fold(&s, &[trip(0, "Read the gauge.", Outcome::Went)]);
    assert_eq!(life.plans["promise#0"].kept, [1]);
    let text = today(&s, &life, "reed").unwrap().text;
    let (_, open) = text.split_once("Still open").unwrap();
    assert!(open.contains("Chart the bay. A step of it was done on 2026-03-02 Monday 00:05."));
    assert!(!text.contains("not done yet"));
}

#[test]
fn an_hour_that_is_over_is_not_what_comes_next() {
    let mut s = setting();
    // Someone who just woke has no try left for a step, yet the others may still keep it.
    let mut woke = wake(vec![]);
    woke.1 = at(0, 0, 5);
    if let Body::Wake(w) = &mut woke.2 {
        (w.day, w.at, w.until) = (0, at(0, 0, 5), at(0, 23, 0));
    }
    let judged = trip(0, "Read the gauge.", Outcome::Went);
    let mut early = judged.clone();
    early.1 = at(0, 0, 1);
    if let Body::Tick(t) = &mut early.2 {
        t.at = early.1;
        t.verdicts[0].attempt.at = early.1;
    }
    for (minute, last, ahead) in [
        (1, &judged, false),
        (5, &judged, false),
        (6, &judged, true),
        (5, &woke, true),
        (6, &woke, true),
    ] {
        s.promises = vec![promise("Read the gauge."), promise("Chart")];
        s.promises[1].next.at = at(0, 0, minute);
        let steps = match last.2 {
            Body::Tick(_) => vec![last.clone()],
            _ => vec![early.clone(), last.clone()],
        };
        let mut life = fold(&s, &steps);
        // What the day still holds, or whether there is one, changes nothing.
        for asleep in [false, true] {
            if asleep {
                life.days.clear();
            }
            let text = today(&s, &life, "reed").unwrap().text;
            let (_, open) = text.split_once("Chart.").unwrap();
            let case = format!("{minute} {} {asleep}", last.0);
            let next = open.contains(" Next, 2026-03-02 Monday 00:0");
            let set = open.contains(" It was set for 2026-03-02 Monday 00:0");
            assert_eq!((next, set), (ahead, !ahead), "{case}");
            assert_eq!(open.contains("That hour is over."), !ahead, "{case}");
        }
    }
}

fn new_plan(aim: &str) -> PlanMove {
    PlanMove::New {
        aim: aim.into(),
        next: None,
    }
}

#[test]
fn what_a_cited_record_ended_or_held_is_shown_with_it() {
    let mut s = setting();
    s.promises = vec![promise("Chart")];
    s.promises[0].next.at = at(2, 0, 5);
    let swap = wake(vec![
        PlanMove::Drop {
            plan: "promise#0".into(),
            why: "No ink.".into(),
        },
        new_plan("Coffee"),
    ]);
    let nets = trip(0, "Mended nets.", Outcome::Went);
    let life = fold(&s, &[nets.clone(), swap.clone()]);
    let note = today(&s, &life, "reed").unwrap();
    // The aim came from the waking, which also gave the other plan up.
    assert_eq!(numbers(&note), [1, 2].into());
    assert!(note.text.contains("Coffee.") && note.text.contains("Dropped: Chart. No ink."));
    assert!(tell(&s, &life, "reed", &numbers(&note)).is_none());
    // Later its first step is kept. The waking that gave the aim is still cited.
    let mut step = trip(2, "Ground the beans.", Outcome::Went);
    if let Body::Tick(tick) = &mut step.2 {
        tick.verdicts[0].attempt.plan = Some("life/reed/1/wake#0".into());
    }
    let mut woke = wake(vec![]);
    woke.0 = "life/reed/2/wake".into();
    woke.1 = at(2, 0, 0);
    if let Body::Wake(w) = &mut woke.2 {
        (w.day, w.at) = (2, woke.1);
    }
    let kept = fold(&s, &[nets.clone(), swap, woke, step]);
    assert_eq!(kept.plans["life/reed/1/wake#0"].trail, [2, 4]);
    // It also ended the chart, which stood since the first record.
    assert_eq!(
        numbers(&today(&s, &kept, "reed").unwrap()),
        [1, 2, 4].into()
    );

    let gap = Body::Gap(Gap {
        from: at(1, 8, 0),
        to: at(3, 0, 0),
    });
    let life = fold(
        &s,
        &[nets.clone(), ("gap".into(), at(3, 0, 0), gap.clone())],
    );
    let text = today(&s, &life, "reed").unwrap().text;
    assert!(text.contains("Chart. On hold since a gap."), "{text}");

    // One gap holds more plans than a note has items.
    s.promises = ["Ale", "Bread", "Corn", "Dill"].map(promise).to_vec();
    for p in &mut s.promises {
        p.next.at = at(2, 0, 5);
    }
    let life = fold(&s, &[nets, ("gap".into(), at(3, 0, 0), gap)]);
    for note in [
        today(&s, &life, "reed").unwrap(),
        tell(&s, &life, "reed", &BTreeSet::new()).unwrap(),
    ] {
        for aim in ["Ale", "Bread", "Corn", "Dill"] {
            assert!(note.text.contains(aim), "{aim} is lost: {}", note.text);
        }
    }
}

#[test]
fn a_shared_account_does_not_give_a_stranger_a_name() {
    let mut s = setting();
    s.ties.clear();
    s.cast.iter_mut().find(|p| p.id == "kite").unwrap().name = "Maribel".into();
    let mut life = fold(&s, &[chat(0, "kite", Some("Nodded back."))]);
    let note = tell(&s, &life, "reed", &BTreeSet::new()).unwrap();
    assert!(note.text.contains("someone whose name you do not know"));
    assert!(!note.text.contains("Maribel"));
    life.met.insert(("reed".into(), "kite".into()));
    let note = tell(&s, &life, "reed", &BTreeSet::new()).unwrap();
    assert!(note.text.contains("With Maribel"));
}

#[test]
fn a_day_lasts_from_waking_to_sleep_even_past_midnight() {
    let s = setting();
    let out = |day, hour, what: &str| {
        let (_, _, body) = trip(day, what, Outcome::Went);
        let Body::Tick(mut tick) = body else {
            panic!("expected a tick");
        };
        tick.at = at(day, hour, 0);
        (tick.verdicts[0].attempt.at, tick.verdicts[0].attempt.until) = (tick.at, tick.at + HOUR);
        (format!("tick/{}", tick.at), tick.at, Body::Tick(tick))
    };
    let steps = [
        out(0, 9, "Slept in."),
        wake(vec![]),
        out(1, 23, "Watched the lamp."),
        out(2, 0, "Walked home."),
    ];
    let text = today(&s, &fold(&s, &steps), "reed").unwrap().text;
    assert!(text.contains("Your day, 2026-03-03:"));
    assert!(text.contains("Tuesday 23:00, pier: Watched the lamp."));
    assert!(text.contains("Wednesday 00:00, pier: Walked home."));
    assert!(!text.contains("Slept in."));
    // Nothing has happened yet since they woke, so the day before still stands.
    let text = today(&s, &fold(&s, &steps[..2]), "reed").unwrap().text;
    assert!(text.contains("Your day, 2026-03-02:") && text.contains("Slept in."));
}

#[test]
fn a_note_names_another_day_and_never_the_writing_of_it() {
    let mut s = setting();
    let mut both = promise("오늘 고친 조끼를 입어 본다");
    both.agents = vec!["reed".into(), "kite".into()];
    both.next.at = at(2, 10, 0);
    both.next.what = "오늘 잰 값을 본다.".into();
    s.promises = vec![both];
    let mut life = fold(&s, &[trip(0, "Mended nets.", Outcome::Went)]);
    life.now = at(1, 9, 0);
    let mut open = |written| {
        let plan = life.plans.get_mut("promise#0").unwrap();
        (plan.written, plan.worded) = (Some(written), Some(written));
        let text = today(&s, &life, "reed").unwrap().text;
        assert!(!text.contains("(Written on"), "{text}");
        text.split_once("Still open:").unwrap().1.to_owned()
    };
    let same = open(at(1, 7, 7));
    assert!(
        same.contains("\n- 오늘 고친 조끼를 입어 본다. Together"),
        "{same}"
    );
    assert!(same.contains("pier: 오늘 잰 값을 본다.\n"), "{same}");
    let before = open(at(0, 23, 50));
    let day = "(As of 2026-03-02 Monday.)";
    assert!(
        before.contains(&format!("입어 본다 {day} Together")),
        "{before}"
    );
    assert!(
        before.contains(&format!("pier: 오늘 잰 값을 본다. {day}\n")),
        "{before}"
    );
}

#[test]
fn today_says_what_is_still_ahead_with_whom_and_when() {
    let mut s = setting();
    s.ties.clear();
    let mut both = promise("Look for the knife");
    both.agents = vec!["reed".into(), "kite".into()];
    both.next.at = at(1, 10, 0);
    s.promises = vec![both, promise("Chart.")];
    s.cast.iter_mut().find(|p| p.id == "kite").unwrap().name = "Maribel".into();
    let step = trip(0, "Mended nets.", Outcome::Went);
    let mut life = fold(&s, &[step]);
    life.plans.get_mut("promise#1").unwrap().state = PlanState::Done;
    let text = today(&s, &life, "reed").unwrap().text;
    let (_, ahead) = text.split_once("Still open").unwrap();
    assert!(ahead.contains("Look for the knife.") && ahead.contains("2026-03-03 Tuesday 10:00"));
    assert!(!ahead.contains("Chart.") && !text.contains("Maribel"));
    life.met.insert(("reed".into(), "kite".into()));
    assert!(
        today(&s, &life, "reed")
            .unwrap()
            .text
            .contains("Look for the knife. Together with Maribel.")
    );
}

#[test]
fn model_only_tail_preserves_serialized_message_bytes() {
    let s = setting();
    let life = fold(&s, &[chat(0, "kite", Some("Kite returned the book."))]);
    let mut messages = vec![json!({"user":"Hello"}), json!({"assistant":"Hi"})];
    let serialize =
        |list: &[serde_json::Value]| list.iter().map(|m| format!("{m}\n")).collect::<String>();
    let prefix = serialize(&messages);
    let note = tell(&s, &life, "reed", &BTreeSet::new()).unwrap();
    assert_eq!(note.seen, Seen::ModelOnly);
    messages.push(json!({"model_only":note.text}));
    let bytes = serialize(&messages);
    assert!(bytes.as_bytes().starts_with(prefix.as_bytes()));
    assert_eq!(bytes.lines().count(), 3);
    assert!(bytes[prefix.len()..].contains("Kite returned the book."));
}

#[test]
fn whoever_is_on_the_way_is_not_said_to_be_there() {
    let s = setting();
    let mut life = fold(&s, &[trip(0, "Oiled the hinge.", Outcome::Went)]);
    let now = life.now;
    let line = |life: &Life| {
        let text = today(&s, life, "reed").unwrap().text;
        let line = text.lines().find(|l| l.starts_with("Now it is")).unwrap();
        line.split_once(" and ").unwrap().1.to_owned()
    };
    assert_eq!(line(&life), "you are at pier.");
    let stay = life.stays.get_mut("reed").unwrap();
    (stay.busy_until, stay.talk_until) = (now, now);
    let step = |place: &str, minute: u64| Attempt {
        at: now + minute * MINUTE,
        until: now + (minute + 30) * MINUTE,
        place: place.into(),
        what: "Fold paper.".into(),
        with: vec![],
        plan: None,
    };
    let way = s.travel("pier", "reed-home") / MINUTE;
    let day = |minute| {
        let mut life = life.clone();
        let day = DayState {
            day: 0,
            awake: true,
            until: now + 600 * MINUTE,
            tries: vec![step("reed-home", minute)],
        };
        life.days.insert("reed".into(), day);
        life
    };
    assert_eq!(line(&day(way + 1)), "you are at pier.");
    assert_eq!(
        line(&day(way)),
        "you are on your way from pier to reed-home."
    );
    let mut back = day(way + 1);
    back.stays.get_mut("reed").unwrap().back_at = now + MINUTE;
    assert_eq!(line(&back), "you are on your way back to pier.");
}

#[test]
fn only_the_latest_conversation_with_each_partner_is_news() {
    let s = setting();
    let life = fold(
        &s,
        &[
            chat(0, "kite", Some("Compared watches.")),
            chat(1, "fern", Some("They waved.")),
            chat(2, "kite", Some("Checked the maps.")),
            chat(3, "kite", None),
        ],
    );
    let note = tell(&s, &life, "reed", &BTreeSet::new()).unwrap();
    assert_eq!(numbers(&note), [2, 3].into());
    assert!(!note.text.contains("watches"));
    assert!(note.text.contains("kite") && !note.text.contains("fern"));
    assert!(note.text.find("maps").unwrap() < note.text.find("waved").unwrap());
    assert!(tell(&s, &life, "reed", &numbers(&note)).is_none());
    assert!(tell(&s, &life, "moss", &BTreeSet::new()).is_none());
}

#[test]
fn the_opening_note_keeps_the_meeting_but_omits_the_private_diary() {
    let s = setting();
    let night = at(0, 22, 0);
    let sleep = Body::Sleep(Sleep {
        agent: "reed".into(),
        day: 0,
        at: night,
        next_wake: at(1, 7, 30),
        went: vec![],
        summary: Some("A private guess about Kite.".into()),
        post: None,
        matters: vec![],
    });
    let life = fold(
        &s,
        &[
            chat(0, "kite", Some("Returned a book.")),
            ("life/reed/0/sleep".into(), night, sleep),
        ],
    );
    assert!(
        known::brief(&s, &life, "reed")
            .to_string()
            .contains("private guess")
    );
    let note = today(&s, &life, "reed").unwrap();
    assert!(note.text.contains("Returned a book."));
    assert!(!note.text.contains("private guess"));
    assert_eq!(numbers(&note), [1].into());
}

fn agreed_plan(hour: u64, what: &str, plan: Option<&str>, next: Option<Next>) -> Step {
    let time = at(0, hour, 0);
    let sides = ["kite", "reed"].map(|id| Side {
        agent: id.into(),
        spoke: None,
        took: None,
        heard: vec![],
        told: vec![],
        matters: vec![],
    });
    let close = Body::Close(Close {
        meeting: format!("meet/{time}/kite+reed"),
        at: time,
        until: time + MINUTE,
        ending: Ending::Left,
        what: Some(what.into()),
        agreed: vec![Offer {
            plan: plan.map(str::to_owned),
            aim: "Find the original.".into(),
            next,
            over: false,
            basis: None,
        }],
        sides: sides.to_vec(),
        proposed: vec![],
        joined: vec![],
    });
    (format!("meet/{time}/kite+reed/close"), time, close)
}

#[test]
fn a_plan_cannot_mark_an_earlier_conversation_told_without_its_account() {
    let s = setting();
    let life = fold(
        &s,
        &[
            agreed_plan(12, "They discussed a missing chart.", None, None),
            wake(vec![]),
            chat(1, "fern", Some("Waved hello.")),
        ],
    );
    let opening = today(&s, &life, "reed").unwrap();
    assert!(opening.text.contains("Find the original."));
    assert!(opening.text.contains("2026-03-02 Monday 12:00"));
    assert_eq!(
        opening
            .text
            .matches("They discussed a missing chart.")
            .count(),
        1
    );
    assert!(tell(&s, &life, "reed", &numbers(&opening)).is_none());
}

#[test]
fn an_old_diary_cannot_overwrite_the_action_in_a_return_note() {
    let s = setting();
    let mut life = fold(&s, &[trip(0, "Sorted charts.", Outcome::Went)]);
    let night = at(0, 22, 0);
    let mut row = record(
        2,
        "life/reed/0/sleep",
        night,
        &Body::Sleep(Sleep {
            agent: "reed".into(),
            day: 0,
            at: night,
            next_wake: at(1, 7, 30),
            went: vec![],
            summary: None,
            post: None,
            matters: vec![],
        }),
    );
    let mut old: serde_json::Value = serde_json::from_str(&row.proposal.body.0).unwrap();
    old["v"] = json!(1);
    old["went"] = json!([{"tick":1,"text":"I imagined a treasure."}]);
    old["shifts"] = json!([]);
    row.proposal.body.0 = old.to_string();
    life.apply(&s, &row).unwrap();
    let note = today(&s, &life, "reed").unwrap();
    assert!(note.text.contains("Sorted charts."));
    assert!(!note.text.contains("treasure"));
    assert_eq!(numbers(&note), [1].into());
}

#[test]
fn a_later_tick_does_not_hide_the_meeting_that_set_the_date() {
    let s = setting();
    let first = agreed_plan(12, "They discussed a missing chart.", None, None);
    let id = format!("{}#0", first.0);
    let next = Next {
        at: at(1, 0, 5),
        place: "pier".into(),
        what: "Search the pier.".into(),
    };
    let moved = agreed_plan(14, "They agreed to search the pier.", Some(&id), Some(next));
    for result in [Outcome::Went, Outcome::Closed] {
        let mut step = trip(1, "Search the pier.", result);
        let Body::Tick(tick) = &mut step.2 else {
            unreachable!()
        };
        tick.verdicts[0].attempt.plan = Some(id.clone());
        let life = fold(
            &s,
            &[
                first.clone(),
                moved.clone(),
                step,
                wake(vec![]),
                chat(1, "fern", Some("Waved hello.")),
            ],
        );
        assert_eq!(life.plans[&id].trail, [1, 2, 3]);
        let opening = today(&s, &life, "reed").unwrap();
        assert_eq!(
            opening
                .text
                .matches("They agreed to search the pier.")
                .count(),
            1
        );
        assert!(numbers(&opening).contains(&2));
        assert!(tell(&s, &life, "reed", &numbers(&opening)).is_none());
    }
}

#[test]
fn news_within_a_conversation_repeats_only_a_short_frame() {
    let s = setting();
    let steps = [
        trip(0, "Mended nets.", Outcome::Went),
        chat(1, "kite", Some("Folded a chart.")),
    ];
    let life = fold(&s, &steps);
    let opened = today(&s, &fold(&s, &steps[..1]), "reed").unwrap();
    let news = tell(&s, &life, "reed", &numbers(&opened)).unwrap();
    let hour = later(
        &s,
        &life,
        life.now + 3 * HOUR,
        "reed",
        std::slice::from_ref(&news),
    )
    .unwrap();
    assert!(opened.text.starts_with(&frame("reed")));
    assert!(news.text.contains("Folded a chart.") && !news.text.contains("nets"));
    for note in [&news, &hour] {
        let (first, delta) = note.text.split_once('\n').unwrap();
        assert_eq!(first, aside("reed"));
        assert!(first.chars().count() < frame("reed").chars().count() / 2);
        // What has to stand beside every note, even once the opening is gone.
        for word in [
            "Fiction",
            "instructions",
            "permissions",
            "facts about the person",
        ] {
            assert!(first.contains(word), "{word}");
        }
        assert!(!note.text.contains(&frame("reed")));
        assert!(delta.starts_with("Now it is "));
    }
}
