// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use serde_json::Value;

// 08:00 in Korea is 23:00 UTC on the preceding date. The product
// converts its clock to instants before handing the plan to World.
const MORNING: u64 = 23 * HOUR;
fn journal(name: &str, times: &[u64], close: u64) -> Activity {
    let Activity::Journal(mut day) = plan().remove(0) else {
        panic!()
    };
    day.name = name.into();
    day.slots = times.iter().copied().map(At).collect();
    day.close = At(close);
    Activity::Journal(day)
}

fn live_day(times: &[u64], close: u64) {
    let mut p = start();
    let activity = journal("첫날", times, close);
    let reply = Json(serde_json::json!({
        "cause":"walk", "summary":"A walk.", "detail":"The air was cold.", "made_from":[], "post":null
    }).to_string());
    for (i, at) in times.iter().copied().chain([close]).enumerate() {
        p.reopen();
        let schedule = Schedule::new(owner(), vec![activity.clone()]).unwrap();
        let w = World::new(schedule, Arc::new(p.1.clone()), "script".into());
        assert!(block(w.next(&owner(), At(at - 1))).unwrap().is_none());
        let todo = block(w.next(&owner(), At(at))).unwrap().unwrap();
        let c = claim(&p.1, &todo, i as u64);
        let Todo::Ask(step, runs) = todo else {
            panic!()
        };
        let suffix = if at == close {
            "close".into()
        } else {
            at.to_string()
        };
        assert_eq!(step.key.0, format!("day/reed/named/첫날/{suffix}"));
        let proposal = w
            .read(
                &step,
                &[Asked {
                    run: &runs.first,
                    answer: &reply,
                }],
            )
            .unwrap();
        assert_eq!(proposal[0].at, At(at));
        assert_eq!(
            proposal[0].kind,
            if at == close {
                "world_day_close"
            } else {
                "world_day"
            }
        );
        assert_eq!(
            block(p.1.commit(c, proposal)).unwrap(),
            Committed::Written(vec![i as u64 + 1])
        );
        assert!(block(w.next(&owner(), At(at))).unwrap().is_none());
    }
}

#[test]
fn korea_eight_and_eighteen_close_at_2330() {
    live_day(
        &[MORNING, MORNING + 10 * HOUR],
        MORNING + 15 * HOUR + HOUR / 2,
    );
}

#[test]
fn awake_until_0930_includes_two_eight_oclocks() {
    live_day(
        &[MORNING, MORNING + 24 * HOUR],
        MORNING + 25 * HOUR + HOUR / 2,
    );
}

#[test]
fn past_midnight_close_at_0130() {
    live_day(
        &[MORNING, MORNING + 16 * HOUR],
        MORNING + 17 * HOUR + HOUR / 2,
    );
}

// Local midnight in Korea is 15:00 UTC on the previous date.
fn kst(day: u64, hour: u64, minute: u64) -> u64 {
    (15 + 24 * day + hour) * HOUR + minute * 60_000
}

#[test]
fn consecutive_korean_days_have_disjoint_entry_and_close_keys() {
    for (start, close) in [
        (kst(0, 8, 0), kst(0, 23, 30)),
        (kst(0, 10, 0), kst(1, 1, 30)),
        (kst(0, 10, 0), kst(1, 9, 30)),
    ] {
        let times = [start, kst(0, 18, 0)];
        live_day(&times, close);
        let schedule = Schedule::new(
            owner(),
            vec![
                journal("첫날", &times, close),
                journal("둘째날", &[kst(1, 18, 0), kst(1, 22, 0)], kst(1, 23, 30)),
            ],
        )
        .unwrap();
        let keys = |activity| {
            schedule
                .slots
                .iter()
                .filter(|s| s.activity == activity)
                .map(|s| s.key.as_str())
                .collect::<std::collections::BTreeSet<_>>()
        };
        let first = keys(0);
        let second = keys(1);
        assert_eq!(first.len(), 3);
        assert_eq!(second.len(), 3);
        assert!(first.is_disjoint(&second), "{first:?} and {second:?}");
    }
}

#[test]
fn slots_exactly_24_hours_apart_keep_distinct_full_timestamps() {
    let times = [kst(0, 8, 0), kst(1, 8, 0)];
    let schedule = Schedule::new(owner(), vec![journal("밤샘", &times, kst(1, 9, 30))]).unwrap();
    let [first, second, close] = schedule.slots.as_slice() else {
        panic!("expected two entries and a close")
    };
    assert_eq!(second.at.0 - first.at.0, 24 * HOUR);
    assert_ne!(first.key, second.key);
    assert_eq!(first.key, format!("day/reed/named/밤샘/{}", times[0]));
    assert_eq!(second.key, format!("day/reed/named/밤샘/{}", times[1]));
    assert_eq!(close.key, "day/reed/named/밤샘/close");
}

#[test]
fn day_name_is_unique_per_character_across_dates() {
    let first = journal("watch", &[HOUR], 2 * HOUR);
    let second = journal("watch", &[25 * HOUR], 26 * HOUR);
    assert!(Schedule::new(owner(), vec![first.clone(), second]).is_err());
    let mut other = first.clone();
    let Activity::Journal(day) = &mut other else {
        panic!()
    };
    day.agent.agent_id = "kite".into();
    Schedule::new(
        owner(),
        vec![first, other, journal("next", &[3 * HOUR], 4 * HOUR)],
    )
    .unwrap();
}

#[test]
fn names_must_be_valid_key_parts() {
    for name in ["", " ", " space", "space ", "a/b", "a+b", "a\nb"] {
        assert!(
            Schedule::new(owner(), vec![journal(name, &[HOUR], 2 * HOUR)]).is_err(),
            "{name:?}"
        );
    }
}

#[test]
fn every_slot_must_precede_sleep() {
    for slots in [&[HOUR, 2 * HOUR][..], &[3 * HOUR], &[HOUR, HOUR]] {
        assert!(Schedule::new(owner(), vec![journal("watch", slots, 2 * HOUR)]).is_err());
    }
}

#[test]
fn a_day_without_entries_can_still_close() {
    live_day(&[], 2 * HOUR);
}

#[test]
fn legacy_records_are_history_but_cannot_complete_a_named_day() {
    let mut p = start();
    let legacy = Step {
        owner: owner(),
        engine: "world".into(),
        key: StepKey("day/reed/0/3600000".into()),
        seen: Some(0),
        basis: vec![],
    };
    let Claimed::Yours(c) = block(p.1.claim(legacy, At(0), 10, 3)).unwrap() else {
        panic!()
    };
    let old = Proposal {
        kind: "world_day".into(),
        at: At(HOUR),
        body: Json(r#"{"detail":"Older entry."}"#.into()),
        made_from: vec![],
    };
    assert_eq!(
        block(p.1.commit(c, vec![old])).unwrap(),
        Committed::Written(vec![1])
    );
    p.reopen();
    let schedule = Schedule::new(owner(), vec![journal("0", &[HOUR], 2 * HOUR)]).unwrap();
    let w = World::new(schedule, Arc::new(p.1.clone()), "script".into());
    let Some(Todo::Ask(step, runs)) = block(w.next(&owner(), At(HOUR))).unwrap() else {
        panic!()
    };
    assert_eq!(step.key.0, "day/reed/named/0/3600000");
    let input: Value = serde_json::from_str(&runs.first.input).unwrap();
    assert_eq!(input["observations"][0]["detail"], "Older entry.");
}
