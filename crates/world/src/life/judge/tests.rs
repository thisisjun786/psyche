// SPDX-License-Identifier: AGPL-3.0-only
use super::{closed_at, tick, trim_at_closing};
use crate::life::{ledger::*, support::*};
use std::collections::{BTreeMap, BTreeSet};

fn visit(place: &str, start: Ms, with: &[&str]) -> Attempt {
    Attempt {
        at: start,
        until: start + HOUR,
        place: place.into(),
        what: "Look around".into(),
        with: with.iter().map(|s| (*s).into()).collect(),
        plan: None,
    }
}

fn awake(s: &Setting, start: Ms) -> Life {
    let mut life = Life::default();
    for person in &s.cast {
        let wake = Wake {
            agent: person.id.clone(),
            day: 0,
            at: start,
            until: start + 18 * HOUR,
            tries: vec![],
            plans: vec![],
            read: vec![],
            comments: vec![],
            gave_up: false,
        };
        life.apply(s, &record(life.seq + 1, "wake", start, &Body::Wake(wake)))
            .unwrap();
        life.days.insert(
            person.id.clone(),
            DayState {
                day: 0,
                awake: true,
                until: start + 18 * HOUR,
                tries: vec![],
            },
        );
    }
    life
}

fn plan(life: &mut Life, agent: &str, attempt: Attempt) {
    life.days.get_mut(agent).unwrap().tries.push(attempt);
}

#[test]
fn crossing_visitors_both_miss() {
    let s = setting();
    let mut life = awake(&s, at(0, 8, 0));
    let t = at(0, 14, 0);
    plan(&mut life, "fern", visit("kite-home", t, &["kite"]));
    plan(&mut life, "kite", visit("fern-home", t, &["fern"]));
    let result = tick(&s, &life, t);
    assert_eq!(result.verdicts.len(), 2);
    for v in &result.verdicts {
        assert_eq!(v.result, Outcome::Went);
        assert_eq!(v.missed, v.attempt.with);
    }
    assert!(result.sights.is_empty() && result.encounters.is_empty());
    life.apply(&s, &record(5, "tick", t, &Body::Tick(result)))
        .unwrap();
    assert_eq!(life.stays["fern"].place, "kite-home");
    assert_eq!(
        life.stays["fern"].what, None,
        "there was nobody to do it with"
    );
}

#[test]
fn every_cast_order_gives_the_same_two_pairs() {
    let mut s = setting();
    let t = at(0, 10, 0);
    let mut life = awake(&s, t - HOUR);
    for id in ["kite", "reed", "fern", "moss"] {
        plan(&mut life, id, visit("pier", t, &[]));
    }
    let expected = tick(&s, &life, t);
    assert_eq!(expected.encounters.len(), 2);
    fn permute(s: &mut Setting, life: &Life, expected: &Tick, i: usize) {
        if i == s.cast.len() {
            assert_eq!(&tick(s, life, expected.at), expected);
        }
        for j in i..s.cast.len() {
            s.cast.swap(i, j);
            permute(s, life, expected, i + 1);
            s.cast.swap(i, j);
        }
    }
    permute(&mut s, &life, &expected, 0);
}

#[test]
fn nobody_sets_out_for_a_promise_before_it_was_made() {
    let s = setting();
    let t = at(0, 10, 0);
    // Fern has been free at home since eight.
    let way = s.travel("fern-home", "cafe");
    assert!(way > 0);
    for (set, result) in [
        (t - way, Outcome::Went),
        (t - way + MINUTE, Outcome::TooFar),
    ] {
        let mut life = awake(&s, t - 2 * HOUR);
        let mut step = visit("cafe", t, &[]);
        step.plan = Some("map".into());
        plan(&mut life, "fern", step);
        life.plans.insert(
            "map".into(),
            Plan {
                agents: vec!["fern".into()],
                aim: "Draw a map.".into(),
                written: None,
                worded: None,
                next: None,
                state: PlanState::Open,
                kept: vec![],
                unanswered: None,
                ended: None,
                trail: vec![],
                changed: 0,
                set,
                by: None,
            },
        );
        assert_eq!(tick(&s, &life, t).verdicts[0].result, result);
    }
}

#[test]
fn a_dated_step_lasts_until_the_doors_close() {
    let mut s = setting();
    let (from, to) = (at(0, 10, 0), at(0, 10, 20));
    let hours = (s.minute(from), s.minute(to));
    let cafe = s.places.iter_mut().find(|p| p.id == "cafe").unwrap();
    cafe.open = vec![hours];
    use Outcome::*;
    for (start, dated, result, ends) in [
        (from, true, Went, to),
        (to - MINUTE, true, Went, to),
        (to, true, Closed, to + HOUR),
        // An own try says itself how long it takes.
        (from, false, Closed, from + HOUR),
    ] {
        let mut life = awake(&s, start - HOUR);
        let mut step = visit("cafe", start, &[]);
        step.until = start + HOUR;
        step.plan = dated.then(|| "map".into());
        plan(&mut life, "fern", step);
        let verdict = &tick(&s, &life, start).verdicts[0];
        assert_eq!((&verdict.result, verdict.attempt.until), (&result, ends));
    }
}

#[test]
fn only_a_valid_free_attempt_moves() {
    let s = setting();
    let t = at(0, 10, 0);
    let mut life = awake(&s, t - 15 * MINUTE);
    plan(&mut life, "fern", visit("nowhere", t, &[]));
    plan(&mut life, "fern", visit("pier", t, &["kite", "unknown"]));
    plan(&mut life, "fern", visit("cafe", t, &[]));
    plan(&mut life, "kite", visit("pier", t, &[]));
    plan(&mut life, "moss", visit("pier", t + 1, &[]));
    plan(&mut life, "reed", visit("pier", t, &[]));
    life.days.get_mut("reed").unwrap().awake = false;
    let result = tick(&s, &life, t);
    use Outcome::*;
    assert_eq!(
        result
            .verdicts
            .iter()
            .map(|v| &v.result)
            .collect::<Vec<_>>(),
        [&UnknownPlace, &Went, &NotFree, &Went, &NotFree]
    );
    assert_eq!(result.verdicts[1].missed, ["unknown"]);
    assert_eq!(result.encounters[0].why, Meaning::First);
    assert_eq!(tick(&s, &life, t - MINUTE).verdicts, vec![]);
}

#[test]
fn travel_starts_when_free_and_needs_twenty_minutes() {
    let s = setting();
    let t = at(0, 10, 0);
    let mut life = awake(&s, t - HOUR);
    plan(&mut life, "fern", visit("pier", t, &[]));
    let first = tick(&s, &life, t);
    life.apply(&s, &record(5, "tick", t, &Body::Tick(first)))
        .unwrap();
    for (mins, result) in [
        (59, Outcome::NotFree),
        (79, Outcome::TooFar),
        (80, Outcome::Went),
    ] {
        let start = t + mins * MINUTE;
        plan(&mut life, "fern", visit("cafe", start, &[]));
        assert_eq!(tick(&s, &life, start).verdicts[0].result, result);
    }
}

#[test]
fn a_promise_or_second_thoughts_end_an_own_activity_but_never_a_talk() {
    let s = setting();
    let t = at(0, 10, 0);
    let mut life = awake(&s, t - HOUR);
    plan(&mut life, "fern", visit("pier", t, &[]));
    let first = tick(&s, &life, t);
    life.apply(&s, &record(5, "tick", t, &Body::Tick(first)))
        .unwrap();
    let start = t + 30 * MINUTE;
    let result = |life: &Life, place: &str, promised: bool| {
        let mut life = life.clone();
        let mut attempt = visit(place, start, &[]);
        attempt.plan = promised.then(|| "promise#0".into());
        plan(&mut life, "fern", attempt);
        tick(&s, &life, start).verdicts[0].result.clone()
    };
    assert_eq!(result(&life, "pier", false), Outcome::NotFree);
    assert_eq!(result(&life, "pier", true), Outcome::Went);
    assert_eq!(result(&life, "cafe", true), Outcome::Went);
    let mut talking = life.clone();
    talking.stays.get_mut("fern").unwrap().talk_until = start + 1;
    assert_eq!(result(&talking, "pier", true), Outcome::NotFree);
    let again = Body::Rethink(Rethink {
        agent: "fern".into(),
        day: 0,
        at: t + 5 * MINUTE,
        about: vec![5],
        tries: vec![],
        plans: vec![],
        gave_up: false,
    });
    for (life, expected) in [(life, Outcome::Went), (talking, Outcome::NotFree)] {
        let mut life = life;
        life.apply(&s, &record(6, "again", t + 5 * MINUTE, &again))
            .unwrap();
        assert_eq!(result(&life, "pier", false), expected);
    }
}

#[test]
fn local_hours_cover_the_whole_visit_even_overnight() {
    let mut s = setting();
    s.places.iter_mut().find(|p| p.id == "cafe").unwrap().open = vec![(1320, 60), (90, 180)];
    let mut life = awake(&s, at(0, 20, 0));
    for (start, end, expected) in [
        (at(0, 21, 59), at(0, 22, 30), Outcome::Closed),
        (at(0, 22, 0), at(1, 1, 0), Outcome::Went),
        (at(1, 0, 0), at(1, 1, 0) + 1, Outcome::Closed),
        (at(1, 0, 30), at(1, 2, 0), Outcome::Closed),
    ] {
        plan(
            &mut life,
            "fern",
            Attempt {
                until: end,
                ..visit("cafe", start, &[])
            },
        );
        assert_eq!(tick(&s, &life, start).verdicts[0].result, expected);
    }
}

#[test]
fn three_share_a_sight_but_only_one_pair_meets() {
    let s = setting();
    let t = at(0, 10, 0);
    let mut life = awake(&s, t - HOUR);
    for id in ["fern", "kite"] {
        plan(&mut life, id, visit("moss-home", t, &[]));
    }
    let result = tick(&s, &life, t);
    assert_eq!(result.sights.len(), 1);
    assert_eq!(result.sights[0].agents, ["fern", "kite", "moss"]);
    assert_eq!(result.encounters.len(), 1);
    assert_eq!(result.encounters[0].agents, ["fern", "kite"]);
    life.apply(&s, &record(5, "tick", t, &Body::Tick(result)))
        .unwrap();
    assert!(life.met.is_empty(), "a sight is no introduction");
    plan(&mut life, "reed", visit("pier", t + HOUR, &[]));
    assert!(tick(&s, &life, t + HOUR).sights.is_empty());
}

#[test]
fn who_comes_to_see_someone_joins_their_talk_and_a_bystander_does_not() {
    let s = setting();
    let t = at(0, 14, 0);
    // Kite comes for Reed. Fern comes for one of them. Moss is just there.
    for to in ["kite", "reed"] {
        let mut life = awake(&s, at(0, 8, 0));
        plan(&mut life, "reed", visit("pier", t, &[]));
        plan(&mut life, "kite", visit("pier", t, &["reed"]));
        plan(&mut life, "fern", visit("pier", t, &[to]));
        plan(&mut life, "moss", visit("pier", t, &[]));
        // Moss has passed the time with everyone today and comes for nobody.
        for pair in ["fern+moss", "kite+moss", "moss+reed"] {
            life.chatted.insert(pair.into(), at(0, 9, 0));
        }
        let result = tick(&s, &life, t);
        assert_eq!(result.sights[0].agents.len(), 4);
        let talks = &result.encounters;
        let groups: Vec<_> = talks.iter().filter(|e| e.group()).collect();
        assert_eq!(groups.len(), 1, "{talks:?}");
        let mut people: Vec<_> = groups[0].people().map(String::as_str).collect();
        people.sort_unstable();
        // Nobody is in two talks at once.
        let all: Vec<_> = talks.iter().flat_map(Encounter::people).collect();
        assert_eq!(all.iter().collect::<BTreeSet<_>>().len(), all.len());
        assert!(!people.contains(&"moss") && people.len() == 3, "{talks:?}");
    }
    // Strangers who came for each other are not split into chance pairs, in whatever order
    // their names stand, and neither is a chain of visits.
    for came in [
        [("fern", "reed"), ("kite", "reed"), ("moss", "reed")],
        [("kite", "fern"), ("moss", "fern"), ("reed", "fern")],
        [("fern", "moss"), ("moss", "kite"), ("kite", "reed")],
    ] {
        let mut life = awake(&s, at(0, 8, 0));
        for id in ["fern", "kite", "moss", "reed"] {
            let with: Vec<_> = came.iter().filter(|(by, _)| *by == id).collect();
            let with: Vec<_> = with.into_iter().map(|(_, to)| *to).collect();
            plan(&mut life, id, visit("pier", t, &with));
        }
        let talks = tick(&s, &life, t).encounters;
        assert_eq!(talks.len(), 1, "{talks:?}");
        assert_eq!(talks[0].people().count(), 4);
    }
    // One who only happens to be there is left out even if they know nobody yet.
    let mut life = awake(&s, at(0, 8, 0));
    for (id, with) in [
        ("reed", None),
        ("kite", Some("reed")),
        ("moss", Some("reed")),
        ("fern", None),
    ] {
        let with: Vec<_> = with.into_iter().collect();
        plan(&mut life, id, visit("pier", t, &with));
    }
    let talks = tick(&s, &life, t).encounters;
    assert_eq!(talks.len(), 1, "{talks:?}");
    assert!(talks[0].people().count() == 3 && talks[0].people().all(|id| id != "fern"));
    // Without a visitor there are only pairs.
    let mut life = awake(&s, at(0, 8, 0));
    for id in ["fern", "kite", "moss", "reed"] {
        plan(&mut life, id, visit("pier", t, &[]));
    }
    assert!(tick(&s, &life, t).encounters.iter().all(|e| !e.group()));
}

#[test]
fn the_last_open_minute_leaves_time_for_a_brief_exchange() {
    let s = setting();
    let close = at(0, 22, 0);
    for (left, why) in [
        (2 * MINUTE, Some(Meaning::Sought)),
        (MINUTE, Some(Meaning::Everyday)),
        (MINUTE - 1, None),
    ] {
        let t = close - left;
        let mut life = awake(&s, t - HOUR);
        for (id, other) in [("kite", "reed"), ("reed", "kite")] {
            let mut step = visit("cafe", t, &[other]);
            step.plan = Some("promise#0".into());
            plan(&mut life, id, step);
        }
        let result = tick(&s, &life, t);
        assert_eq!(result.encounters.first().map(|e| e.why), why);
        assert_eq!(result.sights.len(), 1);
        assert!(result.verdicts.iter().all(|v| v.attempt.until == close));
    }
}

#[test]
fn open_matter_beats_a_visit_and_everyday_in_either_direction() {
    let s = setting();
    let t = at(0, 10, 0);
    let mut life = awake(&s, t - HOUR);
    plan(&mut life, "fern", visit("pier", t, &["kite"]));
    plan(&mut life, "kite", visit("pier", t, &[]));
    plan(&mut life, "reed", visit("pier", t, &[]));
    let yesterday = t - 24 * HOUR;
    life.chatted.extend([
        ("fern+kite".into(), yesterday),
        ("fern+reed".into(), yesterday),
    ]);
    for (of, toward) in [("reed", "kite"), ("kite", "reed")] {
        life.matters.insert(
            "book".into(),
            Matter {
                of: of.into(),
                toward: toward.into(),
                opened: 1,
                settled: None,
                text: "Lost book".into(),
            },
        );
        let result = tick(&s, &life, t);
        assert_eq!(result.encounters[0].agents, ["kite", "reed"]);
        assert_eq!(result.encounters[0].why, Meaning::Unsettled);
    }
    let mut strangers = life.clone();
    strangers.chatted.remove("fern+reed");
    assert_eq!(tick(&s, &strangers, t).encounters[0].why, Meaning::First);
    life.matters.get_mut("book").unwrap().settled = Some(3);
    assert_eq!(tick(&s, &life, t).encounters[0].why, Meaning::Sought);
}

#[test]
fn only_words_make_strangers_known_to_each_other() {
    let s = setting();
    let t = at(0, 10, 0);
    let encounter = Encounter {
        sought_by: None,
        agents: ["fern".into(), "moss".into()],
        place: "pier".into(),
        why: Meaning::First,
        joined: vec![],
    };
    let meeting = meeting_id(t, &encounter);
    let words = Words {
        say: "Morning.".into(),
        does: None,
        offer: None,
        answer: None,
        mentions: vec![],
        leaves: false,
    };
    let nod = Words {
        say: " ".into(),
        does: Some("Nods.".into()),
        ..words.clone()
    };
    for (words, met) in [(None, false), (Some(nod), false), (Some(words), true)] {
        let mut life = awake(&s, t - HOUR);
        life.meeting = Some(Running {
            open: Open {
                meeting: meeting.clone(),
                at: t,
                encounter: encounter.clone(),
                held: true,
            },
            turns: vec![Turn {
                meeting: meeting.clone(),
                n: 1,
                agent: "fern".into(),
                words,
            }],
            records: vec![],
        });
        life.chatted.insert("fern+moss".into(), t);
        let close = Body::Close(Close {
            meeting: meeting.clone(),
            at: t,
            until: t + MINUTE,
            ending: Ending::Silent,
            what: None,
            agreed: vec![],
            sides: vec![],
            proposed: vec![],
            joined: vec![],
        });
        life.apply(&s, &record(life.seq + 1, "close", t, &close))
            .unwrap();
        // Moss heard Fern. Fern still does not know who Moss is.
        let heard: Vec<_> = met
            .then(|| ("moss".into(), "fern".into()))
            .into_iter()
            .collect();
        assert_eq!(life.met.iter().cloned().collect::<Vec<_>>(), heard);
        let mut tomorrow = life.clone();
        for d in tomorrow.days.values_mut() {
            d.until = at(1, 18, 0);
        }
        plan(&mut tomorrow, "fern", visit("pier", at(1, 10, 0), &[]));
        plan(&mut tomorrow, "moss", visit("pier", at(1, 10, 0), &[]));
        let again = tick(&s, &tomorrow, at(1, 10, 0)).encounters;
        assert_eq!(again[0].why, Meaning::Everyday, "never met is said once");
        // They do not stand there wordless again and again on one day.
        for id in ["fern", "moss"] {
            plan(&mut life, id, visit("pier", t + HOUR, &[]));
        }
        assert!(tick(&s, &life, t + HOUR).encounters.is_empty());
    }
}

#[test]
fn everyday_resets_at_local_midnight() {
    let s = setting();
    let t = at(0, 23, 0);
    let mut life = awake(&s, t - HOUR);
    let encounter = Encounter {
        sought_by: None,
        agents: ["fern".into(), "moss".into()],
        place: "pier".into(),
        why: Meaning::Everyday,
        joined: vec![],
    };
    let chat = Body::Chat(Chat {
        meeting: meeting_id(t, &encounter),
        at: t,
        until: t + MINUTE,
        encounter,
        what: Some("Hello".into()),
    });
    life.apply(&s, &record(5, "chat", t, &chat)).unwrap();
    for id in ["fern", "moss"] {
        assert_eq!(life.stays[id].busy_until, t + MINUTE);
    }
    for start in [t + HOUR - 1, t + HOUR] {
        plan(&mut life, "fern", visit("pier", start, &[]));
    }
    assert!(tick(&s, &life, t + HOUR - 1).encounters.is_empty());
    assert_eq!(
        tick(&s, &life, t + HOUR).encounters[0].why,
        Meaning::Everyday
    );
}

#[test]
fn an_open_matter_starts_one_talk_a_day_unless_someone_seeks_the_other() {
    let s = setting();
    let t = at(0, 10, 0);
    let mut life = awake(&s, t - HOUR);
    life.matters.insert(
        "tie/fern+moss".into(),
        Matter {
            of: "fern".into(),
            toward: "moss".into(),
            text: "A page is missing.".into(),
            opened: 0,
            settled: None,
        },
    );
    let encounter = Encounter {
        sought_by: None,
        agents: ["fern".into(), "moss".into()],
        place: "pier".into(),
        why: Meaning::Unsettled,
        joined: vec![],
    };
    let meeting = meeting_id(t, &encounter);
    let open = Body::Open(Open {
        meeting: meeting.clone(),
        at: t,
        encounter,
        held: true,
    });
    let close = Body::Close(Close {
        meeting,
        at: t,
        until: t + MINUTE,
        ending: Ending::Left,
        what: None,
        agreed: vec![],
        sides: vec![],
        proposed: vec![],
        joined: vec![],
    });
    for (key, body) in [("open", open), ("close", close)] {
        life.apply(&s, &record(life.seq + 1, key, t, &body))
            .unwrap();
    }
    let later = t + HOUR;
    let why = |life: &Life, with: &[&str], start| {
        let mut life = life.clone();
        plan(&mut life, "fern", visit("pier", start, with));
        let met = tick(&s, &life, start).encounters;
        met.first().map(|e| e.why)
    };
    assert_eq!(why(&life, &[], later), None);
    assert_eq!(
        why(&life, &["moss"], later),
        Some(Meaning::Everyday),
        "still side by side"
    );
    let promise = |start, both: bool| {
        let mut life = life.clone();
        for (id, other) in [("fern", "moss"), ("moss", "fern")] {
            if both || id == "fern" {
                let mut step = visit("pier", start, &[other]);
                step.plan = Some("promise#0".into());
                plan(&mut life, id, step);
            }
        }
        let met = tick(&s, &life, start).encounters;
        met.first().map(|e| e.why)
    };
    assert_eq!(promise(later, true), Some(Meaning::Sought));
    let alone = promise(later, false);
    assert_eq!(
        alone,
        Some(Meaning::Everyday),
        "only one of them came for it"
    );
    let at_once = t + 2 * MINUTE;
    assert_eq!(
        promise(at_once, true),
        Some(Meaning::Everyday),
        "no second talk"
    );
    assert_eq!(promise(at_once, false), Some(Meaning::Everyday));
    let mut away = life.clone();
    away.stays.get_mut("fern").unwrap().place = "fern-home".into();
    assert_eq!(why(&away, &["moss"], later), Some(Meaning::Sought));
    for day in life.days.values_mut() {
        day.until = at(1, 18, 0);
    }
    assert_eq!(why(&life, &[], at(1, 10, 0)), Some(Meaning::Unsettled));
}

#[test]
fn someone_due_elsewhere_has_left_and_cannot_be_met() {
    let s = setting();
    let t = at(0, 10, 0);
    let mut life = awake(&s, t - HOUR);
    plan(&mut life, "fern", visit("pier", t, &[]));
    let first = tick(&s, &life, t);
    life.apply(&s, &record(5, "tick", t, &Body::Tick(first)))
        .unwrap();
    // Fern is free from eleven and needs twenty minutes to the cafe.
    for (now, leaves_in, met) in [
        (t + HOUR, 20, false),
        (t + HOUR, 21, true),
        (t + HOUR - MINUTE, 20, true),
    ] {
        let mut life = life.clone();
        plan(
            &mut life,
            "fern",
            visit("cafe", now + leaves_in * MINUTE, &[]),
        );
        plan(&mut life, "moss", visit("pier", now, &["fern"]));
        let result = tick(&s, &life, now);
        assert_eq!(!result.encounters.is_empty(), met);
        assert_eq!(result.verdicts[0].missed.is_empty(), met);
    }
}

#[test]
fn who_leaves_an_hour_early_for_a_date_is_gone_from_then_on() {
    let s = setting();
    let t = at(0, 14, 0);
    let mut life = awake(&s, t - HOUR);
    plan(&mut life, "fern", visit("pier", t, &[]));
    let first = tick(&s, &life, t);
    life.apply(&s, &record(5, "tick", t, &Body::Tick(first)))
        .unwrap();
    assert_eq!(life.stays["fern"].busy_until, t + HOUR);
    // The cafe is twenty minutes away. Its hour is a date made at `set`, or nothing of the kind.
    for (set, minute, here, went) in [
        (Some(10), 39, true, true),
        (Some(10), 40, false, true),
        (Some(10), 59, false, true),
        // Made too late to get there, so they never left.
        (Some(45), 50, true, false),
        (None, 50, true, false),
    ] {
        let mut life = life.clone();
        let mut next = visit("cafe", t + HOUR, &[]);
        if let Some(set) = set {
            let mut made = Life::start(&s).plans.remove("seed#0").unwrap();
            made.set = t + set * MINUTE;
            life.plans.insert("tea".into(), made);
            next.plan = Some("tea".into());
        }
        plan(&mut life, "fern", next);
        let now = t + minute * MINUTE;
        let mut watched = life.clone();
        plan(&mut watched, "moss", visit("pier", now, &["fern"]));
        let missed = &tick(&s, &watched, now).verdicts[0].missed;
        assert_eq!(missed.is_empty(), here, "{set:?} {minute}");
        let result = &tick(&s, &life, t + HOUR).verdicts[0].result;
        assert_eq!(*result == Outcome::Went, went, "{set:?} {minute}");
    }
}

#[test]
fn nobody_sets_out_for_closed_doors() {
    let s = setting();
    let t = at(0, 21, 0);
    let mut life = awake(&s, t - 2 * HOUR);
    plan(&mut life, "fern", visit("cafe", t + HOUR, &[]));
    for minutes in [59, 60] {
        let now = t + minutes * MINUTE;
        let mut life = life.clone();
        plan(&mut life, "moss", visit("fern-home", now, &["fern"]));
        let result = tick(&s, &life, now);
        let moss = result.verdicts.iter().find(|v| v.agent == "moss").unwrap();
        assert!(moss.missed.is_empty(), "{minutes}");
    }
}

#[test]
fn who_turns_round_on_the_way_needs_as_long_to_come_back() {
    let s = setting();
    let t = at(0, 14, 0);
    let mut life = awake(&s, t - HOUR);
    plan(&mut life, "fern", visit("pier", t, &[]));
    let first = tick(&s, &life, t);
    life.apply(&s, &record(5, "tick", t, &Body::Tick(first)))
        .unwrap();
    let rethink = |life: &mut Life, minute: u64, tries: Vec<Attempt>| {
        let at = t + minute * MINUTE;
        let body = Body::Rethink(Rethink {
            agent: "fern".into(),
            day: 0,
            at,
            about: vec![],
            tries,
            plans: vec![],
            gave_up: false,
        });
        life.apply(
            &s,
            &record(life.seq + 1, &format!("again/{minute}"), at, &body),
        )
        .unwrap();
    };
    let cafe = |minute: u64| visit("cafe", t + minute * MINUTE, &[]);
    // Free from ten past two, on the way from twenty to three.
    rethink(&mut life, 10, vec![cafe(60)]);
    let here = |life: &Life, minute: u64| {
        let now = t + minute * MINUTE;
        let mut life = life.clone();
        plan(&mut life, "moss", visit("pier", now, &["fern"]));
        let result = tick(&s, &life, now);
        let moss = result.verdicts.iter().find(|v| v.agent == "moss").unwrap();
        moss.missed.is_empty()
    };
    for tries in [vec![], vec![cafe(120)]] {
        let mut life = life.clone();
        rethink(&mut life, 55, tries);
        assert_eq!([56, 69, 70].map(|m| here(&life, m)), [false, false, true]);
    }
    // Whoever has not left yet is simply still there.
    let mut stayed = life.clone();
    rethink(&mut stayed, 35, vec![]);
    assert!(here(&stayed, 56));
    // The same way for another reason is no turning round.
    let mut other = life.clone();
    rethink(
        &mut other,
        55,
        vec![Attempt {
            what: "Eat.".into(),
            ..cafe(60)
        }],
    );
    assert!(!here(&other, 59));
    assert_eq!(tick(&s, &other, t + HOUR).verdicts[0].result, Outcome::Went);
}

#[test]
fn nobody_joins_a_new_talk_before_the_last_one_is_over() {
    let s = setting();
    let t = at(0, 12, 0);
    let mut life = awake(&s, t - HOUR);
    for id in ["fern", "kite"] {
        let stay = Stay {
            place: "pier".into(),
            what: None,
            from: t,
            busy_until: t + 6 * MINUTE,
            talk_until: t + 6 * MINUTE,
            back_at: 0,
            heading: None,
            plan: None,
        };
        life.stays.insert(id.into(), stay);
    }
    for (minutes, met) in [(1, false), (6, true)] {
        let now = t + minutes * MINUTE;
        let mut life = life.clone();
        plan(&mut life, "moss", visit("pier", now, &["fern"]));
        let result = tick(&s, &life, now);
        assert_eq!(result.sights[0].agents.len(), 3);
        assert_eq!(!result.encounters.is_empty(), met);
    }
}

#[test]
fn first_meeting_names_the_visitor_even_when_both_seek() {
    let s = setting();
    let t = at(0, 10, 0);
    for (with, expected) in [(vec![], "moss"), (vec!["moss"], "fern")] {
        let mut life = awake(&s, t - HOUR);
        plan(&mut life, "fern", visit("pier", t, &with));
        plan(&mut life, "moss", visit("pier", t, &["fern"]));
        let result = tick(&s, &life, t);
        assert_eq!(result.encounters[0].why, Meaning::First);
        assert_eq!(result.encounters[0].sought_by.as_deref(), Some(expected));
    }
}

#[test]
fn activity_survives_failure_and_clears_on_sleep() {
    let s = setting();
    let t = at(0, 10, 0);
    let mut life = awake(&s, t - HOUR);
    plan(&mut life, "fern", visit("pier", t, &[]));
    plan(&mut life, "fern", visit("cafe", t + HOUR, &[]));
    for start in [t, t + HOUR] {
        let result = tick(&s, &life, start);
        life.apply(
            &s,
            &record(life.seq + 1, "tick", start, &Body::Tick(result)),
        )
        .unwrap();
        assert_eq!(life.stays["fern"].what.as_deref(), Some("Look around"));
        assert_eq!(life.stays["fern"].place, "pier");
    }
    let sleep = Body::Sleep(Sleep {
        agent: "fern".into(),
        day: 0,
        at: t + HOUR,
        next_wake: t + 8 * HOUR,
        went: vec![],
        summary: None,
        post: None,
        matters: vec![],
    });
    life.apply(&s, &record(7, "sleep", t + HOUR, &sleep))
        .unwrap();
    assert_eq!(life.stays["fern"].what, None);
}

#[test]
fn generated_days_respect_distance_sleep_and_unique_presence() {
    let s = setting();
    for mut seed in 1..=32_u64 {
        let start = at(seed, 8, 0);
        let mut life = awake(&s, start);
        let mut last = BTreeMap::new();
        for person in &s.cast {
            last.insert(person.id.clone(), (person.home.clone(), start));
        }
        let mut draw = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            seed >> 32
        };
        let sleeping = &s.cast[usize::try_from(draw() % 4).unwrap()].id;
        life.days.get_mut(sleeping).unwrap().awake = false;
        for step in 1..=72 {
            let t = start + step * 10 * MINUTE;
            for day in life.days.values_mut() {
                day.tries.clear();
                for _ in 0..draw() % 3 {
                    let place = &s.places[usize::try_from(draw() % 6).unwrap()];
                    let mut attempt = visit(&place.id, t, &[]);
                    attempt.until = t + (draw() % 30 + 1) * MINUTE;
                    day.tries.push(attempt);
                }
            }
            let result = tick(&s, &life, t);
            let mut moved = BTreeSet::new();
            for v in &result.verdicts {
                if v.result == Outcome::Went {
                    assert_ne!(&v.agent, sleeping);
                    assert!(moved.insert(&v.agent));
                    let (place, free) = &last[&v.agent];
                    assert!(t >= free + s.travel(place, &v.attempt.place));
                    last.insert(v.agent.clone(), (v.attempt.place.clone(), v.attempt.until));
                }
            }
            let mut seen = BTreeSet::new();
            for sight in &result.sights {
                for id in &sight.agents {
                    assert_ne!(id, sleeping);
                    assert!(seen.insert(id));
                    assert_eq!(last[id].0, sight.place);
                }
            }
            life.apply(&s, &record(life.seq + 1, "tick", t, &Body::Tick(result)))
                .unwrap();
            for (id, (place, _)) in &last {
                assert_eq!(&life.stays[id].place, place);
            }
        }
    }
}

#[test]
fn meeting_holds_both_until_close_without_shortening_a_stay() {
    let s = setting();
    let t = at(0, 10, 0);
    let mut life = awake(&s, t - HOUR);
    plan(&mut life, "kite", visit("fern-home", t, &[]));
    let result = tick(&s, &life, t);
    let encounter = result.encounters[0].clone();
    life.apply(&s, &record(5, "tick", t, &Body::Tick(result)))
        .unwrap();
    let meeting = meeting_id(t, &encounter);
    let open = Open {
        meeting: meeting.clone(),
        at: t,
        encounter,
        held: true,
    };
    life.apply(&s, &record(6, "open", t, &Body::Open(open.clone())))
        .unwrap();
    life.meeting = Some(Running {
        open,
        turns: vec![],
        records: vec![],
    });
    for id in ["fern", "kite"] {
        plan(&mut life, id, visit("pier", t + 20 * MINUTE, &[]));
    }
    let check = |life: &Life| {
        let result = tick(&s, life, t + 20 * MINUTE);
        assert_eq!(result.verdicts.len(), 2);
        for v in result.verdicts {
            assert_eq!(v.result, Outcome::NotFree);
        }
    };
    check(&life);
    let close = Body::Close(Close {
        meeting,
        at: t,
        until: t + 30 * MINUTE,
        ending: Ending::Left,
        what: None,
        agreed: vec![],
        sides: vec![],
        proposed: vec![],
        joined: vec![],
    });
    life.apply(&s, &record(7, "close", t, &close)).unwrap();
    life.meeting = None;
    check(&life);
    assert_eq!(life.stays["kite"].busy_until, t + HOUR);
    assert_eq!(life.stays["fern"].busy_until, t + 30 * MINUTE);
}

#[test]
fn sleep_and_gap_return_people_home() {
    let s = setting();
    let t = at(0, 10, 0);
    let mut life = awake(&s, t - HOUR);
    for id in ["fern", "moss"] {
        assert_eq!(life.stays[id].from, t - HOUR);
        plan(&mut life, id, visit("pier", t, &[]));
    }
    let first = tick(&s, &life, t);
    life.apply(&s, &record(5, "tick", t, &Body::Tick(first)))
        .unwrap();
    let sleep = Body::Sleep(Sleep {
        agent: "fern".into(),
        day: 0,
        at: t + HOUR,
        next_wake: t + 8 * HOUR,
        went: vec![],
        summary: None,
        post: None,
        matters: vec![],
    });
    life.apply(&s, &record(6, "sleep", t + HOUR, &sleep))
        .unwrap();
    assert_eq!(life.stays["fern"].place, "fern-home");
    life.days.get_mut("fern").unwrap().awake = false;
    plan(
        &mut life,
        "kite",
        visit("fern-home", t + 2 * HOUR, &["fern"]),
    );
    let result = tick(&s, &life, t + 2 * HOUR);
    assert!(result.sights.is_empty());
    assert_eq!(result.verdicts[0].missed, ["fern"]);
    let gap = Body::Gap(Gap {
        from: t + 2 * HOUR,
        to: t + 24 * HOUR,
    });
    life.apply(&s, &record(7, "gap", t + 24 * HOUR, &gap))
        .unwrap();
    for person in s.cast {
        assert_eq!(life.stays[&person.id].place, person.home);
        assert_eq!(life.stays[&person.id].from, t + 24 * HOUR);
    }
}

/// Every minute, one at a time.
fn shut(setting: &Setting, place: &Place, at: Ms, until: Ms) -> Option<Ms> {
    (at / MINUTE..until.div_ceil(MINUTE))
        .map(|minute| minute * MINUTE)
        .find(|&at| {
            let minute = setting.minute(at);
            let open = |&(from, to): &(u32, u32)| {
                let mut hours = (0..1440).map(|n| (from + n) % 1440);
                hours
                    .by_ref()
                    .take_while(|&m| m != to % 1440)
                    .any(|m| m == minute)
            };
            !place.open.is_empty() && !place.open.iter().any(open)
        })
}

#[test]
fn closing_time_cuts_only_what_a_delay_added() {
    let mut cut = 0;
    for case in 0..6000 {
        let mut dice = crate::support::Dice::new(case);
        let mut s = setting();
        s.utc_offset_min = dice.below(1561) as i32 - 720;
        let hours = (0..dice.below(3)).map(|_| {
            let from = dice.below(1440) as u32;
            (from, (from + 240 + dice.below(1199) as u32) % 1440)
        });
        s.places[0].open = hours.collect();
        let place = s.places[0].clone();
        let start = s.begin + dice.below(3 * 1440) * MINUTE + dice.below(2) * dice.below(MINUTE);
        let end = start + 1 + dice.below(240 * MINUTE);
        let delay = dice.below(120 * MINUTE);
        let asked = start..end;
        let mut visit = Attempt {
            at: start + delay,
            until: end + delay,
            place: place.id.clone(),
            what: "Read.".into(),
            with: vec![],
            plan: None,
        };
        let before = visit.clone();
        let closes = shut(&s, &place, before.at, before.until);
        assert_eq!(
            closed_at(&s, &place, before.at, before.until),
            closes,
            "case {case}"
        );
        trim_at_closing(&s, &mut visit, Some(asked.clone()));
        let late = closes.filter(|&end| end > before.at);
        let fits = shut(&s, &place, asked.start, asked.end).is_none();
        // A visit that never fitted the hours keeps its own end and is refused for it.
        let until = late.filter(|_| fits).unwrap_or(before.until);
        assert_eq!(
            visit,
            Attempt {
                until,
                ..before.clone()
            },
            "case {case}"
        );
        if visit != before {
            assert!(
                shut(&s, &place, visit.at, visit.until).is_none(),
                "case {case}"
            );
            cut += 1;
        }
    }
    assert!(cut > 100, "{cut}");
}
