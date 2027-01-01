// SPDX-License-Identifier: AGPL-3.0-only
use super::{ask, ledger::*, support::*};
use psys_outlets::{Json, commit::Record};
use serde_json::{Value, json};

fn gap() -> Body {
    Body::Gap(Gap {
        from: at(0, 9, 0),
        to: at(2, 9, 0),
    })
}

#[test]
fn a_body_reads_back_as_it_was_recorded() {
    let close = Body::Close(Close {
        meeting: "meet/1/kite+reed".into(),
        at: at(0, 14, 0),
        until: at(0, 14, 30),
        ending: Ending::Left,
        what: Some("Kite admitted the loss.".into()),
        agreed: vec![Offer {
            plan: None,
            over: false,
            aim: "Copy the lost pages.".into(),
            next: Some(Next {
                at: at(1, 10, 0),
                place: "pier".into(),
                what: "Read the old marks.".into(),
            }),
            basis: None,
        }],
        sides: vec![Side {
            agent: "reed".into(),
            spoke: None,
            took: None,
            told: vec![],
            heard: vec![],
            matters: vec![MatterMove::Settle {
                matter: "tie/reed+kite".into(),
            }],
        }],
        proposed: vec![],
        joined: vec![],
    });
    let recorded = record(1, "meet/1/kite+reed/close", at(0, 14, 0), &close);
    assert_eq!(super::body(&recorded).unwrap(), Some(close));
}

#[test]
fn an_unknown_version_stops_the_reader() {
    let mut recorded = record(1, "gap/1/2", at(0, 9, 0), &gap());
    let mut body: Value = serde_json::from_str(&recorded.proposal.body.0).unwrap();
    body["v"] = json!(VERSION + 1);
    recorded.proposal.body = Json(body.to_string());
    assert!(
        Life::default().apply(&setting(), &recorded).is_err(),
        "a newer record must not be skipped in silence"
    );
}

#[test]
fn records_apply_once_and_in_order() {
    let setting = setting();
    let mut life = Life::default();
    let recorded = record(2, "gap/1/2", at(0, 9, 0), &gap());
    life.apply(&setting, &recorded).unwrap();
    let after = life.clone();
    assert!(life.apply(&setting, &recorded).is_err());
    let earlier = record(1, "gap/0/1", at(0, 8, 0), &gap());
    assert!(life.apply(&setting, &earlier).is_err());
    assert_eq!(life, after);
}

#[test]
fn records_from_the_older_schedule_only_move_the_position() {
    let mut recorded = record(1, "meet/kite+reed@1/open", at(0, 9, 0), &gap());
    recorded.proposal.kind = "world_open".into();
    recorded.proposal.body = Json("{}".into());
    let mut life = Life::default();
    life.apply(&setting(), &recorded).unwrap();
    assert_eq!(
        life,
        Life {
            seq: 1,
            now: at(0, 9, 0),
            ..Life::default()
        }
    );
}

#[test]
fn local_minutes_follow_the_offset_and_the_next_one_is_always_ahead() {
    let setting = setting();
    assert_eq!(setting.minute(at(0, 0, 0)), 0);
    assert_eq!(setting.minute(at(3, 23, 59)), 1439);
    assert_eq!(setting.upcoming(at(0, 7, 0), 7 * 60), at(1, 7, 0));
    assert_eq!(setting.upcoming(at(0, 23, 30), 30), at(1, 0, 30));
    assert_eq!(setting.stamp(at(0, 0, 0)), "2026-03-02 Monday 00:00");
    assert_eq!(setting.stamp(at(0, 0, 0) - 1), "2026-03-01 Sunday 23:59");
    // A leap day and a turn of the year, around local midnight.
    assert_eq!(date(11_016), "2000-02-29");
    assert_eq!(date(20_453), "2025-12-31");
}

#[test]
fn a_step_is_named_by_days_and_a_local_time_still_ahead() {
    let setting = setting();
    let now = at(0, 23, 30);
    let when = |days: u64, time: &str| ask::when(&setting, now, &json!({"days":days,"at":time}));
    assert_eq!(when(0, "23:45"), Some(at(0, 23, 45)));
    assert_eq!(when(1, "00:15"), Some(at(1, 0, 15)));
    assert_eq!(when(0, "23:30"), None);
    assert_eq!(when(0, "09:00"), None);
    assert_eq!(when(1, "24:00"), None);
    assert_eq!(when(u64::MAX, "10:00"), None);
}

#[test]
fn a_mislabeled_world_record_stops_replay_without_advancing_the_clock() {
    let mut row = record(1, "gap/1/2", 2, &gap());
    row.proposal.kind = "life_chat".into();
    let mut life = Life::start(&setting());
    let before = life.clone();
    assert!(life.apply(&setting(), &row).is_err());
    assert_eq!(life, before);
}

#[test]
fn replay_keeps_the_v1_meeting_and_discards_private_interpretations() {
    let at = at(0, 9, 0);
    let mut old = record(1, "meet/1/kite+reed/close", at, &gap());
    old.proposal.kind = "life_close".into();
    old.proposal.body = Json(json!({
        "v":1,"kind":"close","meeting":"meet/1/kite+reed","at":at,"until":at+MINUTE,
        "what":"They compared maps.","agreed":[],"ending":"left",
        "sides":[
            {"agent":"kite","felt":"Private worry.","heard":[],"told":[],"matters":[],
              "shifts":[{"toward":"reed","way":"closer","because":["this"],"note":"Private trust."}]},
            {"agent":"reed","felt":"Private doubt.","heard":[],"told":[],"matters":[],"shifts":[]}
        ]
    }).to_string());
    let s = setting();
    let mut life = Life::start(&s);
    life.apply(&s, &old).unwrap();
    assert_eq!(life.known["kite"][0].what, "They compared maps.");
    assert!(!serde_json::to_string(&life).unwrap().contains("Private"));
    assert!(old.proposal.body.0.contains("Private trust."));
}

/// `events` records of an ordinary life: days, words, posts, talks and an evening alone.
fn long_history(setting: &Setting, events: usize) -> Vec<Record> {
    let mut records: Vec<Record> = vec![];
    let mut push = |key: String, at: Ms, body: Body| {
        records.push(record(records.len() as Seq + 1, &key, at, &body));
        records.len() < events
    };
    for day in 0.. {
        for c in &setting.cast {
            let wake = Body::Wake(Wake {
                agent: c.id.clone(),
                day,
                at: at(day.into(), 9, 0),
                until: at(day.into(), 22, 0),
                tries: vec![],
                plans: vec![PlanMove::New {
                    aim: format!("Sketch the pier, study {day}."),
                    next: None,
                }],
                read: vec![],
                comments: vec![],
                gave_up: false,
            });
            if !push(
                format!("life/{}/{day}/wake", c.id),
                at(day.into(), 9, 0),
                wake,
            ) {
                return records;
            }
        }
        for n in 0..12 {
            let now = at(day.into(), 10, n * 5);
            let pair = [("fern", "kite"), ("moss", "reed")][n as usize % 2];
            let encounter = Encounter {
                place: "pier".into(),
                agents: [pair.0.into(), pair.1.into()],
                why: Meaning::Everyday,
                sought_by: None,
                joined: vec![],
            };
            let body = match n % 3 {
                0 => Body::In(In {
                    source: format!("letter-{day}-{n}"),
                    revision: 1,
                    author: "visitor".into(),
                    to: if n % 2 == 0 {
                        vec![]
                    } else {
                        vec!["kite".into()]
                    },
                    text: format!("The ferry left late on day {day}."),
                    at: now,
                }),
                1 => Body::Tick(Tick {
                    at: now,
                    verdicts: vec![],
                    sights: vec![],
                    encounters: vec![encounter],
                }),
                _ => {
                    let at = now - 5 * MINUTE;
                    let pair = [("fern", "kite"), ("moss", "reed")][(n as usize - 1) % 2];
                    let encounter = Encounter {
                        agents: [pair.0.into(), pair.1.into()],
                        ..encounter
                    };
                    Body::Chat(Chat {
                        meeting: meeting_id(at, &encounter),
                        at,
                        until: at + MINUTE,
                        encounter,
                        what: Some(format!("They compared the marks of day {day}.")),
                    })
                }
            };
            if !push(format!("step/{day}/{n}"), now, body) {
                return records;
            }
        }
        for c in &setting.cast {
            let sleep = Body::Sleep(Sleep {
                agent: c.id.clone(),
                day,
                at: at(day.into(), 22, 0),
                next_wake: at(u64::from(day) + 1, 9, 0),
                went: vec![],
                summary: Some(format!("A quiet day {day}.")),
                post: Some(format!("Day {day} is over.")),
                matters: vec![],
            });
            if !push(
                format!("life/{}/{day}/sleep", c.id),
                at(day.into(), 22, 0),
                sleep,
            ) {
                return records;
            }
        }
    }
    records
}

fn replay(setting: &Setting, records: &[Record]) -> Life {
    let mut life = Life::start(setting);
    for record in records {
        life.apply(setting, record).unwrap();
    }
    life
}

#[test]
fn a_long_history_replays_to_one_life_and_a_refused_record_leaves_it_alone() {
    let s = setting();
    let records = long_history(&s, 2000);
    let life = replay(&s, &records);
    // A copy handed out halfway neither follows the original nor holds it back.
    let mut resumed = replay(&s, &records[..1000]);
    let half = resumed.clone();
    for record in &records[1000..] {
        resumed.apply(&s, record).unwrap();
    }
    assert_eq!(resumed, life);
    assert_eq!(half, replay(&s, &records[..1000]));
    let count = |kind: &str| {
        let of_kind = records.iter().filter(|r| r.proposal.kind == kind);
        of_kind.count()
    };
    let woke: usize = life.woke.values().map(Vec::len).sum();
    assert_eq!(woke, count("life_wake"));
    assert_eq!(life.posts.len(), count("life_sleep") + count("life_in") / 2);
    let talks: usize = s.cast.iter().map(|c| life.meetings(&c.id).count()).sum();
    assert_eq!(talks, 2 * count("life_chat"));

    let whole = serde_json::to_string(&life).unwrap();
    let mut same = life.clone();
    let mut refuse = |record: &Record| {
        assert!(same.apply(&s, record).is_err());
        assert_eq!(same, life);
        assert_eq!(serde_json::to_string(&same).unwrap(), whole);
    };
    refuse(records.last().unwrap());
    // One of each kind, out of order, then in order but unreadable in turn.
    let mut kinds = std::collections::BTreeSet::new();
    for old in records.iter().filter(|r| kinds.insert(&r.proposal.kind)) {
        refuse(old);
        let mut next = old.clone();
        next.seq = life.seq + 1;
        let body: Value = serde_json::from_str(&old.proposal.body.0).unwrap();
        let mut newer = body.clone();
        newer["v"] = json!(VERSION + 1);
        let mut lacking = body;
        lacking.as_object_mut().unwrap().remove("at");
        for broken in [newer.to_string(), lacking.to_string(), "{".into()] {
            next.proposal.body = Json(broken);
            refuse(&next);
        }
        next.proposal = old.proposal.clone();
        next.proposal.kind = "life_unheard_of".into();
        refuse(&next);
    }
    assert_eq!(kinds.len(), 5);
}

/// Prints how the time grows with the history:
/// `cargo test --release -p psys-world --lib replay_time -- --ignored --nocapture`
#[test]
#[ignore = "a measurement"]
fn replay_time() {
    let s = setting();
    for events in [500, 1000, 2000, 4000, 8000, 16000] {
        let records = long_history(&s, events);
        let mut times: Vec<_> = (0..5)
            .map(|_| {
                let start = std::time::Instant::now();
                std::hint::black_box(replay(&s, &records));
                start.elapsed()
            })
            .collect();
        times.sort();
        println!("{events} events: {:?}", times[2]);
    }
}
