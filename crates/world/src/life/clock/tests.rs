// SPDX-License-Identifier: AGPL-3.0-only
use super::{first_wake, instant, next, wake_at, wakes_after};
use crate::life::{ledger::*, support::*};
use psys_outlets::outlets::SourceRef;
use std::collections::{BTreeMap, BTreeSet};

fn attempt(at: Ms) -> Attempt {
    Attempt {
        at,
        until: at + HOUR,
        place: "pier".into(),
        what: "Count boats.".into(),
        with: vec![],
        plan: None,
    }
}

fn words(id: &str, at: Ms) -> Outside {
    Outside::Words {
        source: SourceRef {
            id: id.into(),
            revision: 1,
        },
        author: "wren".into(),
        to: vec!["fern".into()],
        text: "The ferry is cancelled.".into(),
        at,
    }
}

struct Sim {
    setting: Setting,
    life: Life,
    outside: Vec<Outside>,
    keys: BTreeSet<String>,
}

impl Sim {
    fn new(count: usize) -> Self {
        let mut setting = setting();
        setting.cast.truncate(count);
        Self {
            life: Life::start(&setting),
            setting,
            outside: vec![],
            keys: BTreeSet::new(),
        }
    }

    fn due(&self, now: Ms) -> Option<Due> {
        next(&self.setting, &self.life, None, &self.outside, now)
    }

    fn timer(&self, now: Ms) -> Ms {
        let t = wake_at(&self.setting, &self.life, None, &self.outside, now).unwrap();
        assert!(t > now);
        t
    }

    fn commit(&mut self, due: &Due, body: Body) {
        let t = instant(&self.life, due);
        assert!(t >= self.life.now, "{due:?}");
        assert!(self.keys.insert(due.key()), "duplicate {due:?}");
        let row = record(self.life.seq + 1, &due.key(), t, &body);
        self.life.apply(&self.setting, &row).unwrap();
    }

    fn wake(&mut self, due: &Due, until: Ms, tries: Vec<Attempt>) {
        let Due::Wake { agent, day, at } = due else {
            panic!("{due:?}")
        };
        self.commit(
            due,
            Body::Wake(Wake {
                agent: agent.clone(),
                day: *day,
                at: *at,
                until,
                tries,
                plans: vec![],
                read: vec![],
                comments: vec![],
                gave_up: false,
            }),
        );
    }

    fn step(&mut self, now: Ms) -> Option<Due> {
        let due = self.due(now)?;
        match &due {
            Due::Wake { agent, at, .. } => {
                let person = self.setting.person(agent).unwrap();
                let until = self.setting.upcoming(*at, person.sleeps);
                let noon = self.setting.upcoming(*at, 720);
                let tries = [noon, *at + MINUTE]
                    .into_iter()
                    .filter(|t| t + HOUR <= until)
                    .map(attempt)
                    .collect();
                self.wake(&due, until, tries);
            }
            Due::Sleep { agent, day, at } => {
                let person = self.setting.person(agent).unwrap();
                self.sleep(
                    &due,
                    agent,
                    *day,
                    *at,
                    self.setting.upcoming(*at, person.wakes),
                );
            }
            Due::Tick { at } => self.commit(
                &due,
                Body::Tick(Tick {
                    at: *at,
                    verdicts: vec![],
                    sights: vec![],
                    encounters: vec![],
                }),
            ),
            Due::Outside(Outside::Words {
                source,
                author,
                to,
                text,
                at,
            }) => self.commit(
                &due,
                Body::In(In {
                    source: source.id.clone(),
                    revision: source.revision,
                    author: author.clone(),
                    to: to.clone(),
                    text: text.clone(),
                    at: *at,
                }),
            ),
            Due::Outside(Outside::Talked { agent, until, .. }) => self.commit(
                &due,
                Body::Talked(Talked {
                    agent: agent.clone(),
                    until: *until,
                }),
            ),
            Due::Gap { from, to } => self.commit(
                &due,
                Body::Gap(Gap {
                    from: *from,
                    to: *to,
                }),
            ),
            Due::Rethink {
                agent,
                day,
                at,
                about,
            } => self.commit(
                &due,
                Body::Rethink(Rethink {
                    agent: agent.clone(),
                    day: *day,
                    at: *at,
                    about: about.clone(),
                    tries: vec![],
                    plans: vec![],
                    gave_up: false,
                }),
            ),
            _ => panic!("{due:?}"),
        }
        Some(due)
    }

    fn sleep(&mut self, due: &Due, agent: &str, day: u32, at: Ms, next_wake: Ms) {
        self.commit(
            due,
            Body::Sleep(Sleep {
                agent: agent.into(),
                day,
                at,
                next_wake,
                went: vec![],
                summary: None,
                post: None,
                matters: vec![],
            }),
        );
    }

    fn run(&mut self, end: Ms, by_timer: bool) -> Vec<Due> {
        let mut now = self.setting.begin;
        let mut steps = vec![];
        while now <= end {
            while let Some(due) = self.step(now) {
                steps.push(due);
            }
            if by_timer {
                now = self.timer(now);
                assert!(self.due(now).is_some());
                assert!(self.due(now - 1).is_none());
            } else {
                now += MINUTE;
            }
        }
        steps
    }
}

#[test]
fn three_days_share_one_noon_tick() {
    let mut sim = Sim::new(4);
    sim.setting.begin = at(0, 5, 0);
    let steps = sim.run(at(3, 1, 0), true);
    for day in 0..3_u32 {
        let n = u64::from(day);
        for (id, wake, sleep) in [
            ("fern", at(n, 7, 0), at(n, 23, 0)),
            ("kite", at(n, 8, 0), at(n + 1, 0, 30)),
            ("moss", at(n, 5, 0), at(n, 21, 0)),
            ("reed", at(n, 7, 30), at(n, 23, 30)),
        ] {
            assert!(steps.contains(&Due::Wake {
                agent: id.into(),
                day,
                at: wake
            }));
            assert!(steps.contains(&Due::Sleep {
                agent: id.into(),
                day,
                at: sleep
            }));
            assert!(steps.contains(&Due::Tick { at: wake + MINUTE }));
        }
        assert!(steps.contains(&Due::Tick { at: at(n, 12, 0) }));
    }
    assert_eq!(steps.len(), 39);
}

#[test]
fn all_nighter_ends_at_0930() {
    let mut sim = Sim::new(1);
    let wake = sim.due(at(0, 7, 0)).unwrap();
    let end = at(1, 9, 30);
    sim.wake(&wake, end, vec![attempt(at(1, 8, 0))]);
    assert_eq!(sim.step(end), Some(Due::Tick { at: at(1, 8, 0) }));
    let sleep = sim.due(end).unwrap();
    assert_eq!(
        sleep,
        Due::Sleep {
            agent: "fern".into(),
            day: 0,
            at: end
        }
    );
    sim.sleep(&sleep, "fern", 0, end, end + HOUR);
    assert_eq!(sim.timer(end), at(1, 14, 30));
}

#[test]
fn a_week_off_closes_once() {
    for (hour, minute, count) in [(12, 0, 4), (0, 15, 1), (0, 30, 0)] {
        let mut sim = Sim::new(4);
        sim.run(at(0, 9, 0), true);
        let from = sim.life.now;
        let to = at(7, hour, minute);
        assert_eq!(sim.step(to), Some(Due::Gap { from, to }));
        assert!(
            sim.life
                .days
                .values()
                .all(|d| !d.awake && d.tries.is_empty())
        );
        for _ in 0..count {
            assert!(matches!(sim.step(to), Some(Due::Wake { day: 1, at, .. }) if at == to));
        }
        assert_eq!(sim.step(to), None);
        if hour == 0 {
            assert_eq!(sim.life.days["moss"].until, at(7, 5, 0));
        }
    }
}

#[test]
fn grace_runs_from_the_end() {
    let mut sim = Sim::new(1);
    let start = at(0, 7, 0);
    assert!(matches!(sim.step(start + HOUR), Some(Due::Wake { .. })));
    let limit = start + MINUTE + HOUR + sim.setting.rules.grace_ms;
    assert!(matches!(sim.due(limit + 1), Some(Due::Gap { .. })));
    assert_eq!(sim.step(limit), Some(Due::Tick { at: start + MINUTE }));
    assert_eq!(sim.step(at(0, 13, 0)), Some(Due::Tick { at: at(0, 12, 0) }));
}

#[test]
fn rollback_keeps_the_last_instant() {
    let mut sim = Sim::new(1);
    let start = at(0, 7, 0);
    sim.step(start).unwrap();
    sim.outside.push(words("late", start - MINUTE));
    assert!(matches!(sim.step(MIDNIGHT), Some(Due::Outside(_))));
    assert!(matches!(sim.step(MIDNIGHT), Some(Due::Rethink { at, .. }) if at == start));
    assert_eq!(sim.life.now, start);
    assert_eq!(sim.timer(MIDNIGHT), at(0, 23, 0));
}

#[test]
fn offset_keeps_recorded_times() {
    let mut sim = Sim::new(1);
    sim.run(at(0, 12, 0), true);
    sim.setting.utc_offset_min = -60;
    assert_eq!(sim.timer(sim.life.now), at(0, 23, 0));
    let sleep = sim.due(at(0, 23, 0)).unwrap();
    sim.sleep(&sleep, "fern", 0, at(0, 23, 0), at(1, 9, 12));
    sim.setting.utc_offset_min = 180;
    assert_eq!(sim.timer(sim.life.now), at(1, 9, 12));
}

#[test]
fn nobody_falls_asleep_in_the_middle_of_a_talk() {
    let mut sim = Sim::new(1);
    sim.step(at(0, 7, 0)).unwrap();
    let day = sim.life.days.get_mut("fern").unwrap();
    day.tries.clear();
    let bed = day.until;
    let over = bed + 2 * MINUTE;
    sim.life.stays.get_mut("fern").unwrap().talk_until = over;
    assert_eq!(sim.due(over - 1), None);
    assert_eq!(sim.timer(bed), over);
    let Some(Due::Sleep { at, .. }) = sim.due(over) else {
        panic!("expected sleep");
    };
    assert_eq!(at, over);
    // Nor does a short grace send them home before it is over.
    sim.setting.rules.grace_ms = 10_000;
    assert_eq!(sim.due(bed + MINUTE), None);
    assert!(matches!(sim.due(over + 10_001), Some(Due::Gap { .. })));
}

#[test]
fn no_gap_sends_two_home_from_a_talk_because_of_a_third() {
    let mut sim = Sim::new(3);
    sim.run(at(0, 8, 0), true);
    sim.setting.rules.grace_ms = 10_000;
    let bed = at(0, 21, 0);
    for d in sim.life.days.values_mut() {
        d.tries.clear();
        d.until = at(0, 23, 0);
    }
    sim.life.days.get_mut("moss").unwrap().until = bed;
    let over = bed + 2 * MINUTE;
    for id in ["fern", "kite"] {
        sim.life.stays.get_mut(id).unwrap().talk_until = over;
    }
    assert!(matches!(sim.due(over - 1), Some(Due::Sleep { agent, .. }) if agent == "moss"));
    assert!(matches!(sim.due(over), Some(Due::Gap { .. })));
}

/// At home, where there is no way to go.
fn up_at(s: &Setting, life: &Life, agent: &str, talk: Ms, at: Ms) -> bool {
    let next = Next {
        at,
        place: s.person(agent).unwrap().home.clone(),
        what: "Opens the door.".into(),
    };
    super::up_for(s, life, agent, talk, &next)
}

#[test]
fn whoever_sleeps_late_is_up_for_a_date_only_once_rested() {
    let s = setting();
    let mut life = Life::start(&s);
    // Reed is usually up from 7:30 to 23:30 and needs five hours.
    assert!(!up_at(&s, &life, "reed", 0, at(0, 7, 29)));
    assert!(up_at(&s, &life, "reed", 0, at(0, 7, 30)));
    // A world that begins in the middle of a day is slept through until the next waking.
    let mut late = s.clone();
    late.begin = at(0, 10, 0);
    assert!(!up_at(&late, &life, "reed", 0, at(0, 12, 0)));
    assert!(up_at(&late, &life, "reed", 0, at(1, 7, 30)));
    let mut day = DayState {
        day: 0,
        awake: true,
        until: at(1, 3, 0),
        tries: vec![],
    };
    let up = |life: &Life, t| up_at(&s, life, "reed", 0, t);
    life.days.insert("reed".into(), day.clone());
    assert!(up(&life, at(1, 2, 59)));
    assert!(!up(&life, at(1, 7, 59)), "asleep past the usual hour");
    assert!(up(&life, at(1, 8, 0)), "up for it after five hours");
    assert!(up(&life, at(2, 8, 0)));
    day.until = at(0, 23, 30);
    life.days.insert("reed".into(), day.clone());
    assert!(up(&life, at(1, 8, 0)));
    // Already asleep, for longer than usual.
    day.awake = false;
    day.until = at(1, 9, 0);
    life.days.insert("reed".into(), day);
    assert!(!up(&life, at(1, 8, 59)));
    assert!(up(&life, at(1, 9, 0)));
}

#[test]
fn being_up_follows_every_night_to_come() {
    let mut s = setting();
    let reed = s.cast.iter().position(|c| c.id == "reed").unwrap();
    // Short nights skip a waking again and again. One crosses midnight, one is exactly enough.
    for (wakes, sleeps, hours) in [
        (240, 1410, 5),
        (270, 1410, 5),
        (450, 1410, 5),
        (480, 30, 9),
        (300, 1260, 24),
        (450, 1410, 0),
    ] {
        (s.cast[reed].wakes, s.cast[reed].sleeps) = (wakes, sleeps);
        s.rules.min_sleep_ms = hours * HOUR;
        let person = &s.cast[reed];
        let life = Life::start(&s);
        let (mut up, mut bed, mut slept_from) = (first_wake(&s, person), 0, Ms::MAX);
        for step in 0..12 * 48 {
            let t = MIDNIGHT + step * HOUR / 2;
            while bed <= t {
                if bed > 0 {
                    up = wakes_after(&s, person, bed);
                    slept_from = bed;
                }
                bed = s.upcoming(up, sleeps);
            }
            assert_eq!(
                up_at(&s, &life, "reed", 0, t),
                t >= up || t.saturating_sub(slept_from) >= (hours * HOUR).max(1),
                "{wakes} {}",
                s.stamp(t)
            );
        }
    }
    // The end of the talk they are in puts off that night, and with it the next waking.
    (s.cast[reed].wakes, s.cast[reed].sleeps) = (270, 1410);
    s.rules.min_sleep_ms = 5 * HOUR;
    let mut life = Life::start(&s);
    let day = DayState {
        day: 0,
        awake: true,
        until: at(0, 23, 30),
        tries: vec![],
    };
    life.days.insert("reed".into(), day);
    let morning = at(1, 4, 30);
    assert!(up_at(&s, &life, "reed", at(0, 23, 30), morning));
    assert!(!up_at(&s, &life, "reed", at(0, 23, 31), morning));
    // The farthest date anyone can name is answered at once.
    up_at(&s, &life, "reed", 0, Ms::MAX);
}

#[test]
fn outside_waits_and_counts_once() {
    let mut sim = Sim::new(1);
    let later = words("ferry", at(0, 7, 0));
    let first = Outside::Talked {
        agent: "fern".into(),
        source: SourceRef {
            id: "visit".into(),
            revision: 2,
        },
        until: at(0, 6, 30),
    };
    sim.outside = vec![later.clone(), first.clone(), later.clone()];
    assert_eq!(sim.timer(MIDNIGHT), at(0, 6, 30));
    assert_eq!(sim.step(at(0, 6, 29)), None);
    let t = at(0, 7, 0);
    assert_eq!(sim.step(t), Some(Due::Outside(first)));
    assert_eq!(sim.step(t), Some(Due::Outside(later)));
    assert!(matches!(sim.step(t), Some(Due::Wake { .. })));
    assert_eq!(sim.step(t), None);
}

#[test]
fn a_talk_already_told_does_not_count_again_under_another_name() {
    let mut sim = Sim::new(2);
    let talked = |agent: &str, id: &str, until| Outside::Talked {
        agent: agent.into(),
        source: SourceRef {
            id: id.into(),
            revision: 1,
        },
        until,
    };
    let told = talked("fern", "noon", at(0, 6, 30));
    sim.outside = vec![told.clone()];
    let t = at(0, 6, 50);
    assert_eq!(sim.step(t), Some(Due::Outside(told)));
    // The first exchange cannot be read any more, or the wall clock went back.
    let other = talked("kite", "tea", at(0, 6, 20));
    let later = talked("fern", "evening", at(0, 6, 40));
    sim.outside = vec![
        talked("fern", "noon-2", at(0, 6, 30)),
        talked("fern", "earlier", at(0, 6, 10)),
        other.clone(),
        later.clone(),
    ];
    assert_eq!(sim.step(t), Some(Due::Outside(other)));
    assert_eq!(sim.step(t), Some(Due::Outside(later)));
    assert_eq!(sim.step(t), None);
}

#[test]
fn timer_matches_minute_polling() {
    let run = |timer| {
        let mut sim = Sim::new(4);
        sim.outside.push(words("wind", at(1, 11, 27)));
        sim.run(at(4, 0, 30), timer)
    };
    assert_eq!(run(true), run(false));
}

fn meeting() -> (Sim, Open) {
    let mut sim = Sim::new(2);
    let t = at(0, 9, 0);
    sim.run(t, true);
    let encounter = Encounter {
        place: "pier".into(),
        agents: ["fern".into(), "kite".into()],
        why: Meaning::First,
        sought_by: None,
        joined: vec![],
    };
    let open = Open {
        meeting: meeting_id(t, &encounter),
        at: t,
        encounter,
        held: true,
    };
    let due = Due::Open {
        at: t,
        encounter: open.encounter.clone(),
    };
    sim.commit(&due, Body::Open(open.clone()));
    sim.life.meeting = Some(Running {
        open: open.clone(),
        turns: vec![],
        records: vec![],
    });
    (sim, open)
}

fn close(sim: &mut Sim, open: &Open, now: Ms, agreed: Vec<Offer>) -> String {
    let due = Due::Close {
        meeting: open.meeting.clone(),
    };
    assert_eq!(
        next(&sim.setting, &sim.life, Some(due.clone()), &[], now),
        Some(due.clone())
    );
    assert_eq!(instant(&sim.life, &due), open.at);
    sim.commit(
        &due,
        Body::Close(Close {
            meeting: open.meeting.clone(),
            at: open.at,
            until: open.at + HOUR,
            ending: Ending::Left,
            what: None,
            agreed,
            sides: vec![],
            proposed: vec![],
            joined: vec![],
        }),
    );
    sim.life.meeting = None;
    due.key()
}

#[test]
fn meeting_and_waiting_encounter_precede_one_gap() {
    let (mut sim, open) = meeting();
    let later = at(7, 3, 0);
    let turn = Due::Turn {
        meeting: open.meeting.clone(),
        n: 0,
        agent: "fern".into(),
    };
    assert_eq!(
        next(&sim.setting, &sim.life, Some(turn.clone()), &[], later),
        Some(turn.clone())
    );
    sim.commit(
        &turn,
        Body::Turn(Turn {
            meeting: open.meeting.clone(),
            n: 0,
            agent: "fern".into(),
            words: None,
        }),
    );
    close(&mut sim, &open, later, vec![]);
    let mut encounter = open.encounter;
    encounter.why = Meaning::Everyday;
    encounter.agents = ["moss".into(), "reed".into()];
    let chat = Due::Chat {
        at: open.at,
        encounter: encounter.clone(),
    };
    assert_eq!(
        next(&sim.setting, &sim.life, Some(chat.clone()), &[], later),
        Some(chat.clone())
    );
    sim.commit(
        &chat,
        Body::Chat(Chat {
            meeting: meeting_id(open.at, &encounter),
            at: open.at,
            until: open.at + MINUTE,
            encounter,
            what: None,
        }),
    );
    assert_eq!(
        sim.step(later),
        Some(Due::Gap {
            from: open.at,
            to: later
        })
    );
    assert_eq!(sim.step(later), None);
}

#[test]
fn cancellation_at_1500_precedes_the_1900_attempt() {
    let mut sim = Sim::new(1);
    let wake = sim.due(at(0, 7, 0)).unwrap();
    let trip = at(0, 19, 0);
    sim.wake(&wake, at(0, 23, 0), vec![attempt(trip)]);
    let heard = at(0, 15, 0);
    sim.outside.push(words("cancel", heard));
    assert!(matches!(sim.step(trip), Some(Due::Outside(_))));
    assert_eq!(
        sim.step(trip),
        Some(Due::Rethink {
            agent: "fern".into(),
            day: 0,
            at: heard,
            about: vec![2],
        })
    );
    assert_eq!(sim.step(trip), None);
}

#[test]
fn a_completed_meeting_reopens_what_is_left_of_the_day() {
    let (mut sim, open) = meeting();
    let left = attempt(at(0, 19, 0));
    for id in ["fern", "kite"] {
        sim.life.days.get_mut(id).unwrap().tries.clear();
    }
    sim.life.days.get_mut("kite").unwrap().tries.push(left);
    // With nothing left to do, there must be an hour to fill.
    let late = open.at + 2 * HOUR;
    sim.life.days.get_mut("fern").unwrap().until = late - 1;
    let mut early = Sim {
        life: sim.life.clone(),
        ..Sim::new(2)
    };
    early.life.days.get_mut("fern").unwrap().until = late;
    let due = Due::Close {
        meeting: open.meeting.clone(),
    };
    let side = |id: &str| Side {
        agent: id.into(),
        spoke: None,
        took: None,
        told: vec![],
        heard: vec![],
        matters: vec![],
    };
    let close = Body::Close(Close {
        meeting: open.meeting.clone(),
        at: open.at,
        until: open.at + HOUR,
        ending: Ending::Left,
        what: Some("They spoke.".into()),
        agreed: vec![],
        sides: vec![side("fern"), side("kite")],
        proposed: vec![],
        joined: vec![],
    });
    early.commit(&due, close.clone());
    early.life.meeting = None;
    assert!(matches!(early.due(open.at), Some(Due::Rethink { agent, .. }) if agent == "fern"));
    sim.commit(&due, close);
    sim.life.meeting = None;
    // Fern had nothing left to do and is nearly in bed, so only Kite is asked again.
    assert_eq!(
        sim.due(open.at),
        Some(Due::Rethink {
            agent: "kite".into(),
            day: 0,
            at: open.at,
            about: vec![sim.life.seq],
        })
    );
    assert!(!sim.life.unweighed.contains_key("fern"));
}

#[test]
fn no_addressed_words_no_rethink() {
    let mut sim = Sim::new(2);
    sim.outside.push(words("early", at(0, 6, 0)));
    let mut post = words("post", at(0, 9, 0));
    if let Outside::Words { to, .. } = &mut post {
        to.clear();
    }
    sim.outside.push(post);
    let steps = sim.run(at(0, 12, 0), true);
    assert!(!steps.iter().any(|d| matches!(d, Due::Rethink { .. })));
    assert_eq!(steps.last(), Some(&Due::Tick { at: at(0, 12, 0) }));
}

#[test]
fn two_words_one_rethink_before_tick() {
    let mut sim = Sim::new(2);
    let t = at(0, 12, 0);
    sim.run(t - MINUTE, true);
    let n = sim.life.seq;
    sim.outside = vec![words("one", t), words("two", t)];
    for _ in 0..2 {
        assert!(matches!(sim.step(t), Some(Due::Outside(_))));
    }
    assert_eq!(
        sim.step(t),
        Some(Due::Rethink {
            agent: "fern".into(),
            day: 0,
            at: t,
            about: vec![n + 1, n + 2],
        })
    );
    assert_eq!(sim.step(t), Some(Due::Tick { at: t }));
    assert_eq!(sim.step(t), None);
}

fn date(at: Ms) -> Next {
    Next {
        at,
        place: "cafe".into(),
        what: "Compare charts.".into(),
    }
}

fn agreement() -> (Sim, String) {
    let (mut sim, open) = meeting();
    let offers = [at(0, 9, 59), at(0, 12, 30), at(1, 10, 0)].map(|t| Offer {
        plan: None,
        over: false,
        aim: "Draw a map.".into(),
        next: Some(date(t)),
        basis: None,
    });
    let words = |offer, answer| {
        Some(Words {
            say: "Well.".into(),
            does: None,
            offer,
            answer,
            mentions: vec![],
            leaves: false,
        })
    };
    let turn = |n, agent: &str, words| Turn {
        meeting: open.meeting.clone(),
        n,
        agent: agent.into(),
        words,
    };
    for (offer, n) in offers.iter().zip([1, 3, 5]) {
        let yes = Answer {
            offer: n,
            yes: true,
        };
        sim.life.meeting.as_mut().unwrap().turns.extend([
            turn(n, "fern", words(Some(offer.clone()), None)),
            turn(n + 1, "kite", words(None, Some(yes))),
        ]);
    }
    let key = close(&mut sim, &open, open.at, offers.into());
    (sim, format!("{key}#1"))
}

#[test]
fn agreement_replaces_collisions_for_both() {
    let (mut sim, id) = agreement();
    let s = setting();
    let t = at(0, 12, 30);
    for (agent, other) in [("fern", "kite"), ("kite", "fern")] {
        let (own, rest) = sim.life.days[agent].tries.split_first().unwrap();
        // What they were at before it ends in time to get there.
        let leave = t - s.travel(&own.place, "cafe");
        assert_eq!(leave, at(0, 12, 10));
        assert_eq!((own.at, own.until, &own.plan), (at(0, 12, 0), leave, &None));
        assert_eq!(
            rest,
            [Attempt {
                at: t,
                until: t + HOUR,
                place: "cafe".into(),
                what: "Compare charts.".into(),
                with: vec![other.into()],
                plan: Some(id.clone()),
            }]
        );
    }
    let noon = at(0, 12, 0);
    assert_eq!(sim.step(t), Some(Due::Tick { at: noon }));
    assert_eq!(sim.step(t), Some(Due::Tick { at: t }));
    assert!(sim.life.days.values().all(|d| d.tries.is_empty()));
}

#[test]
fn an_early_date_wakes_them_the_first_time_and_after_a_gap_too() {
    let mut s = setting();
    let reed = s.person("reed").unwrap().clone();
    let way = s.travel(&reed.home, "pier");
    let early = |day| Next {
        at: at(day, 7, 30),
        place: "pier".into(),
        what: "Reads the gauge.".into(),
    };
    let promise = |next| Promise {
        agents: vec!["reed".into()],
        aim: "Read the gauge.".into(),
        next,
        since: MIDNIGHT,
    };
    s.promises = vec![promise(early(0)), promise(early(3))];
    let life = Life::start(&s);
    assert_eq!(super::first_rise(&s, &life, &reed), at(0, 7, 30) - way);
    let gap = Body::Gap(Gap {
        from: at(0, 1, 0),
        to: at(3, 2, 0),
    });
    let life = fold(&s, &[("gap".into(), at(3, 2, 0), gap)]);
    assert_eq!(life.days["reed"].until, at(3, 7, 30) - way);
}

#[test]
fn a_day_thought_over_holds_the_steps_its_plans_have_now() {
    let mut s = setting();
    s.promises = [15, 20, 21, 18, 22, 17]
        .map(|hour| Promise {
            agents: vec!["reed".into(), "kite".into()],
            aim: "Read the gauge.".into(),
            next: date(at(0, hour, 0)),
            since: MIDNIGHT,
        })
        .into();
    let step = |hour, plan: Option<&str>| Attempt {
        at: at(0, hour, 0),
        until: at(0, hour, 30),
        place: "cafe".into(),
        what: "Compare charts.".into(),
        with: vec![],
        plan: plan.map(Into::into),
    };
    let wake = Body::Wake(Wake {
        agent: "reed".into(),
        day: 0,
        at: at(0, 7, 30),
        until: at(0, 23, 30),
        tries: vec![],
        plans: vec![],
        read: vec![],
        comments: vec![],
        gave_up: false,
    });
    let key = "life/reed/0/again/2";
    let own = format!("{key}#0");
    let rethink = Body::Rethink(Rethink {
        agent: "reed".into(),
        day: 0,
        at: at(0, 9, 0),
        about: vec![],
        tries: vec![
            step(10, None),
            // Agreed on in a line that has been taken back since.
            step(12, Some("meet/1/kite+reed/close#0")),
            step(15, Some("promise#0")),
            // Moved there by such a line.
            step(16, Some("promise#1")),
            // The same hour, but moved to another place by such a line.
            Attempt {
                place: "pier".into(),
                ..step(21, Some("promise#2"))
            },
            step(17, Some(&own)),
        ],
        plans: vec![
            PlanMove::New {
                aim: "Learn to row.".into(),
                next: Some(date(at(0, 17, 0))),
            },
            PlanMove::Drop {
                plan: "promise#4".into(),
                why: "Rain.".into(),
            },
        ],
        gave_up: false,
    });
    let life = fold(
        &s,
        &[
            ("life/reed/0/wake".into(), at(0, 7, 30), wake),
            (key.into(), at(0, 9, 0), rethink),
        ],
    );
    let hours: Vec<_> = life.days["reed"].tries.iter().map(|a| a.at).collect();
    // The one at 18 was not in the day, because it had been called off in such a line. The
    // one at 22 they let go themselves, and the one at 17 gave way to their own.
    assert_eq!(hours, [10, 15, 17, 18, 20, 21].map(|h| at(0, h, 0)));
    assert_eq!(life.days["reed"].tries[2].plan.as_ref(), Some(&own));
    let mut places = life.days["reed"].tries.iter().map(|a| a.place.as_str());
    assert!(places.all(|place| place == "cafe"));
}

#[test]
fn only_time_added_by_the_clock_is_cut_at_closing() {
    let mut s = setting();
    s.places.iter_mut().find(|p| p.id == "cafe").unwrap().open =
        vec![(9 * 60, 12 * 60), (13 * 60, 22 * 60)];
    let close = at(0, 22, 0);
    let visit = |start, end| Attempt {
        place: "cafe".into(),
        until: end,
        ..attempt(start)
    };
    let day = |free, tries| super::lay(&s, ("pier", free), at(0, 23, 0), vec![], tries, None);
    let short = visit(at(0, 21, 35), at(0, 21, 55));
    let later = attempt(at(0, 22, 20));
    let tries = day(at(0, 21, 30), vec![short.clone(), later.clone()]);
    assert_eq!(tries[0], visit(at(0, 21, 50), close));
    assert_eq!(tries[1].at, later.at);

    // A closed door still gets a verdict, as does a visit written past closing.
    let late = day(at(0, 21, 40), vec![short]);
    assert_eq!(late, [visit(close, at(0, 22, 20))]);
    let long = visit(at(0, 21, 50), at(0, 22, 10));
    assert_eq!(day(at(0, 21, 30), vec![long.clone()]), [long]);

    // The original visit ran into the lunch break, even though it ended before 22:00.
    let lunch = visit(at(0, 11, 55), at(0, 12, 15));
    assert_eq!(
        day(at(0, 21, 30), vec![lunch]),
        [visit(at(0, 21, 50), at(0, 22, 10))]
    );
}

#[test]
fn a_new_date_leaves_room_for_what_was_planned_around_it() {
    const M: Ms = 60_000;
    let s = setting();
    assert_eq!(s.travel("cafe", "pier"), 20 * M);
    let own = |place: &str, from: Ms, to: Ms| Attempt {
        at: MIDNIGHT + from * M,
        until: MIDNIGHT + to * M,
        place: place.into(),
        what: "Draw.".into(),
        with: vec![],
        plan: None,
    };
    let later = || Attempt {
        plan: Some("old".into()),
        ..own("pier", 1200, 1260)
    };
    let next = Next {
        at: MIDNIGHT + 840 * M,
        place: "pier".into(),
        what: "Read.".into(),
    };
    for (acts, want) in [
        (
            vec![own("pier", 820, 850), own("pier", 890, 940)],
            vec![(false, 820, 840), (true, 840, 900), (false, 900, 950)],
        ),
        // There is time to get there, or they stay where they are.
        (
            vec![own("cafe", 780, 850)],
            vec![(false, 780, 820), (true, 840, 900)],
        ),
        (
            vec![own("cafe", 815, 850)],
            vec![(true, 840, 900), (false, 920, 955)],
        ),
        (
            vec![own("cafe", 835, 870)],
            vec![(true, 840, 900), (false, 920, 955)],
        ),
        // What the way there leaves too little of begins on arrival, however far the next date.
        (
            vec![own("cafe", 900, 925), later()],
            vec![(true, 840, 900), (false, 920, 945), (true, 1200, 1260)],
        ),
        // One thing listed twice is done once.
        (
            vec![own("cafe", 930, 960), own("cafe", 930, 960)],
            vec![(true, 840, 900), (false, 930, 960)],
        ),
        // Two things for one hour are both done.
        (
            vec![
                own("cafe", 930, 960),
                Attempt {
                    what: "Eat.".into(),
                    ..own("cafe", 930, 950)
                },
            ],
            vec![(true, 840, 900), (false, 930, 960), (false, 960, 980)],
        ),
        // What was put off until another date is still no date.
        (
            vec![
                own("cafe", 835, 870),
                Attempt {
                    plan: Some("old".into()),
                    ..own("cafe", 920, 980)
                },
            ],
            vec![(true, 840, 900), (true, 920, 980), (false, 980, 1015)],
        ),
        // A date is only cut short by what does follow it.
        (
            vec![
                own("cafe", 860, 900),
                Attempt {
                    plan: Some("old".into()),
                    ..own("pier", 905, 965)
                },
            ],
            vec![(true, 840, 900), (true, 905, 965), (false, 985, 1025)],
        ),
        (
            vec![
                Attempt {
                    plan: Some("old".into()),
                    ..own("pier", 1320, 1380)
                },
                own("cafe", 1365, 1380),
            ],
            vec![(true, 840, 900), (true, 1320, 1345), (false, 1365, 1380)],
        ),
        // What waits for the end of a date keeps its length, long or short.
        (
            vec![own("cafe", 840, 930)],
            vec![(true, 840, 900), (false, 920, 1010)],
        ),
        (
            vec![own("cafe", 815, 960)],
            vec![(true, 840, 900), (false, 920, 1065)],
        ),
        // The date listed again is dropped, whatever else is listed before it.
        (
            vec![own("cafe", 835, 870), own("pier", 840, 900)],
            vec![(true, 840, 900), (false, 920, 955)],
        ),
        // What was put off ends no other date either.
        (
            vec![
                own("cafe", 830, 870),
                Attempt {
                    plan: Some("old".into()),
                    ..own("pier", 910, 970)
                },
            ],
            vec![(true, 840, 900), (true, 910, 970), (false, 990, 1030)],
        ),
        // Two that wait for one date both keep their length.
        (
            vec![own("cafe", 832, 862), own("pier", 838, 1038)],
            vec![(true, 840, 900), (false, 920, 950), (false, 970, 1170)],
        ),
        // Nor does what finds no room between two dates cut the first.
        (
            vec![
                Attempt {
                    plan: Some("old".into()),
                    ..own("pier", 780, 840)
                },
                own("cafe", 815, 855),
            ],
            vec![(true, 780, 840), (true, 840, 900), (false, 920, 960)],
        ),
        // What only seems to follow it cuts nothing.
        (
            vec![
                Attempt {
                    plan: Some("old".into()),
                    ..own("pier", 720, 730)
                },
                own("pier", 740, 760),
                Attempt {
                    what: "Eat.".into(),
                    ..own("cafe", 750, 790)
                },
            ],
            vec![
                (true, 720, 740),
                (false, 740, 760),
                (false, 780, 790),
                (true, 840, 900),
            ],
        ),
        // Nothing was meant to end a date that came up later.
        (
            vec![own("cafe", 900, 960)],
            vec![(true, 840, 900), (false, 920, 980)],
        ),
        // A date cut short earlier stays so only while something still follows it.
        (
            vec![
                Attempt {
                    plan: Some("old".into()),
                    ..own("pier", 760, 770)
                },
                own("cafe", 790, 830),
            ],
            vec![(true, 760, 770), (false, 790, 820), (true, 840, 900)],
        ),
        (
            vec![
                Attempt {
                    plan: Some("old".into()),
                    ..own("pier", 780, 795)
                },
                own("cafe", 815, 855),
            ],
            vec![(true, 780, 840), (true, 840, 900), (false, 920, 960)],
        ),
        (
            vec![Attempt {
                plan: Some("old".into()),
                ..own("pier", 700, 710)
            }],
            vec![(true, 700, 760), (true, 840, 900)],
        ),
        // All that a later date runs into wait for it, one after the other.
        (
            vec![
                own("pier", 845, 855),
                Attempt {
                    what: "Eat.".into(),
                    ..own("pier", 855, 920)
                },
            ],
            vec![(true, 840, 900), (false, 900, 910), (false, 910, 975)],
        ),
        // From one date to the next there is a way too.
        (
            vec![Attempt {
                plan: Some("old".into()),
                ..own("cafe", 900, 960)
            }],
            vec![(true, 840, 880), (true, 900, 960)],
        ),
        // And time to get away from it.
        (
            vec![own("cafe", 855, 930)],
            vec![(true, 840, 900), (false, 920, 995)],
        ),
        // At the same instant the date comes first. At the same place it is the date itself.
        (
            vec![own("cafe", 840, 900)],
            vec![(true, 840, 900), (false, 920, 980)],
        ),
        (vec![own("pier", 840, 900)], vec![(true, 840, 900)]),
        (
            vec![own("pier", 844, 849)],
            vec![(true, 840, 900), (false, 900, 905)],
        ),
    ] {
        let mut life = Life::start(&s);
        life.days.insert(
            "reed".into(),
            DayState {
                day: 0,
                awake: true,
                until: MIDNIGHT + 1380 * M,
                tries: acts.clone(),
            },
        );
        let agents = ["reed".to_owned(), "kite".to_owned()];
        super::schedule(
            &mut life,
            (&s, MIDNIGHT + 720 * M),
            &agents,
            "reed",
            "p",
            &next,
        );
        let min = |at: Ms| (at - MIDNIGHT) / M;
        let span = |a: &Attempt| (a.plan.is_some(), min(a.at), min(a.until));
        let got: Vec<_> = life.days["reed"].tries.iter().map(span).collect();
        assert_eq!(got, want, "{acts:?}");
    }
}

#[test]
fn a_date_that_gave_way_to_another_stays_out_of_the_day() {
    let mut s = setting();
    s.promises = [(0, "Read the gauge."), (0, "Mend the net.")]
        .map(|(minute, aim)| Promise {
            agents: vec!["reed".into(), "kite".into()],
            aim: aim.into(),
            next: date(at(0, 9, minute)),
            since: MIDNIGHT,
        })
        .into();
    let chosen = Attempt {
        at: at(0, 9, 0),
        until: at(0, 10, 0),
        place: "cafe".into(),
        what: "Compare charts.".into(),
        with: vec!["kite".into()],
        plan: Some("promise#1".into()),
    };
    let wake = Body::Wake(Wake {
        agent: "reed".into(),
        day: 0,
        at: at(0, 7, 30),
        until: at(0, 23, 30),
        tries: vec![chosen.clone()],
        plans: vec![],
        read: vec![],
        comments: vec![],
        gave_up: false,
    });
    let tick = Body::Tick(Tick {
        at: at(0, 9, 0),
        verdicts: vec![],
        sights: vec![],
        encounters: vec![],
    });
    let rethink = Body::Rethink(Rethink {
        agent: "reed".into(),
        day: 0,
        at: at(0, 9, 0),
        about: vec![],
        tries: vec![],
        plans: vec![],
        gave_up: false,
    });
    let mut steps = vec![("life/reed/0/wake".into(), at(0, 7, 30), wake)];
    assert_eq!(fold(&s, &steps).days["reed"].tries, [chosen]);
    steps.push(("tick/1".into(), at(0, 9, 0), tick));
    steps.push(("life/reed/0/again/2".into(), at(0, 9, 0), rethink));
    assert!(fold(&s, &steps).days["reed"].tries.is_empty());
}

#[test]
fn an_instant_is_judged_only_once() {
    let s = setting();
    let t = at(0, 15, 0);
    let mut life = Life::start(&s);
    for id in ["kite", "reed"] {
        let day = DayState {
            day: 0,
            awake: true,
            until: at(0, 23, 0),
            tries: vec![attempt(t)],
        };
        life.days.insert(id.into(), day);
    }
    life.now = t;
    // Reed's step came back after this was written. A second judgement could put someone in
    // two places at once, so for Reed too the hour is over.
    let judged = Body::Tick(Tick {
        at: t,
        verdicts: vec![Verdict {
            agent: "kite".into(),
            attempt: attempt(t),
            result: Outcome::Went,
            missed: vec![],
        }],
        sights: vec![],
        encounters: vec![],
    });
    let row = record(life.seq + 1, "tick/1", t, &judged);
    life.apply(&s, &row).unwrap();
    assert!(
        ["kite", "reed"]
            .iter()
            .all(|id| life.days[*id].tries.is_empty())
    );
}

#[test]
fn nobody_wakes_into_an_instant_already_judged() {
    let s = setting();
    let t = at(0, 9, 0);
    let row = |seq, key: &str, body: &Body| record(seq, key, t, body);
    let tick = Body::Tick(Tick {
        at: t,
        verdicts: vec![],
        sights: vec![],
        encounters: vec![],
    });
    // The waking stands a second time, after the line that held it was taken back.
    let woke = Body::Wake(Wake {
        agent: "reed".into(),
        day: 0,
        at: t,
        until: at(0, 23, 0),
        tries: vec![attempt(t), attempt(t + HOUR)],
        plans: vec![],
        read: vec![],
        comments: vec![],
        gave_up: false,
    });
    for (judged, left) in [(false, vec![t, t + HOUR]), (true, vec![t + HOUR])] {
        let mut life = Life::start(&s);
        if judged {
            life.apply(&s, &row(1, "tick/1", &tick)).unwrap();
        }
        life.apply(&s, &row(2, "life/reed/0/wake/after/1", &woke))
            .unwrap();
        let tries: Vec<_> = life.days["reed"].tries.iter().map(|a| a.at).collect();
        assert_eq!(tries, left, "{judged}");
    }
}

#[test]
fn a_step_that_comes_back_after_its_hour_moves_nobody() {
    let mut s = setting();
    s.cast.retain(|p| p.id == "reed");
    s.ties.clear();
    s.seeds.clear();
    // Called off in a line that was taken back later, the first is not in what was written.
    s.promises = [15, 21]
        .map(|hour| Promise {
            agents: vec!["reed".into()],
            aim: "Read the gauge.".into(),
            next: date(at(0, hour, 0)),
            since: MIDNIGHT,
        })
        .into();
    let wake = Body::Wake(Wake {
        agent: "reed".into(),
        day: 0,
        at: at(0, 7, 30),
        until: at(0, 23, 30),
        tries: vec![],
        plans: vec![],
        read: vec![],
        comments: vec![],
        gave_up: false,
    });
    let tick = Body::Tick(Tick {
        at: at(0, 19, 0),
        verdicts: vec![],
        sights: vec![],
        encounters: vec![],
    });
    let life = fold(
        &s,
        &[
            ("life/reed/0/wake".into(), at(0, 7, 30), wake),
            ("tick/1".into(), at(0, 19, 0), tick),
        ],
    );
    let ahead = Due::Tick { at: at(0, 21, 0) };
    assert_eq!(next(&s, &life, None, &[], at(0, 19, 5)), None);
    assert_eq!(next(&s, &life, None, &[], at(0, 21, 0)), Some(ahead));
}

#[test]
fn a_late_promise_ends_at_bedtime() {
    let s = setting();
    let mut life = Life::start(&s);
    let day = DayState {
        day: 0,
        awake: true,
        until: at(0, 22, 0),
        tries: vec![],
    };
    life.days.insert("reed".into(), day);
    let pair = ["kite".into(), "reed".into()];
    super::schedule(
        &mut life,
        (&s, at(0, 21, 0)),
        &pair,
        "reed",
        "promise#0",
        &date(at(0, 21, 50)),
    );
    assert_eq!(life.days["reed"].tries[0].until, at(0, 22, 0));
}

#[test]
fn moving_then_dropping_changes_the_other_schedule() {
    let (mut sim, id) = agreement();
    sim.life.plans.insert(
        id.clone(),
        Plan {
            agents: vec!["fern".into(), "kite".into()],
            aim: "Draw a map.".into(),
            written: None,
            worded: None,
            next: Some(date(at(0, 12, 30))),
            state: PlanState::Open,
            kept: vec![],
            unanswered: None,
            ended: None,
            trail: vec![sim.life.seq],
            changed: 0,
            set: 0,
            by: None,
        },
    );
    let moved = at(0, 17, 0);
    for (t, change) in [
        (
            at(0, 10, 0),
            PlanMove::Next {
                plan: id.clone(),
                next: date(moved),
            },
        ),
        (
            at(0, 11, 0),
            PlanMove::Drop {
                plan: id.clone(),
                why: "Rain.".into(),
            },
        ),
    ] {
        sim.outside.push(words(&t.to_string(), t));
        sim.step(t).unwrap();
        let due = sim.due(t).unwrap();
        assert!(matches!(due, Due::Rethink { .. }));
        sim.commit(
            &due,
            Body::Rethink(Rethink {
                agent: "fern".into(),
                day: 0,
                at: t,
                about: vec![sim.life.seq],
                tries: vec![],
                plans: vec![change],
                gave_up: false,
            }),
        );
        if t == at(0, 10, 0) {
            let tries = &sim.life.days["kite"].tries;
            let hours: Vec<_> = tries.iter().map(|a| (a.at, a.plan.is_some())).collect();
            assert_eq!(hours, [(at(0, 12, 0), false), (moved, true)]);
            assert_eq!(tries[1].with, ["fern"]);
        }
    }
    let left = &sim.life.days["kite"].tries;
    assert_eq!(left.len(), 1);
    assert_eq!((left[0].at, &left[0].plan), (at(0, 12, 0), &None));
}

#[test]
fn generated_days_never_rewind_repeat_or_stay_open() {
    for seed in 1..=64_u32 {
        let mut state = seed;
        let mut draw = || {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            state >> 8
        };
        let mut sim = Sim::new(4);
        for person in &mut sim.setting.cast {
            person.wakes = 300 + draw() % 300;
            person.sleeps = 1080 + draw() % 360;
        }
        let mut awake = BTreeMap::new();
        let mut now = MIDNIGHT;
        let end = at(5, 0, 0);
        while now <= end {
            while let Some(step) = sim.step(now) {
                match step {
                    Due::Wake { agent, day, .. } => assert_eq!(awake.insert(agent, day), None),
                    Due::Sleep { agent, day, .. } => assert_eq!(awake.remove(&agent), Some(day)),
                    Due::Gap { .. } => awake.clear(),
                    _ => {}
                }
            }
            if now == end {
                break;
            }
            let pause = if draw() % 7 == 0 { 8 * HOUR } else { 0 };
            now = (sim.timer(now) + pause).min(end);
        }
        assert!(awake.is_empty(), "seed {seed}: {awake:?}");
    }
}

#[test]
fn what_could_not_be_done_is_thought_about_with_the_rest_of_the_day() {
    let s = setting();
    let act = |hour: u64, what: &str| Attempt {
        at: at(0, hour, 0),
        until: at(0, hour + 1, 0),
        place: "cafe".into(),
        what: what.into(),
        with: vec![],
        plan: None,
    };
    let wake = Body::Wake(Wake {
        agent: "reed".into(),
        day: 0,
        at: at(0, 7, 30),
        until: at(0, 23, 30),
        tries: vec![act(12, "Draw the boat."), act(15, "Show the drawing.")],
        plans: vec![],
        read: vec![],
        comments: vec![],
        gave_up: false,
    });
    for (result, asked) in [
        (Outcome::Went, false),
        (Outcome::NotFree, true),
        (Outcome::TooFar, true),
        (Outcome::Closed, true),
    ] {
        let tick = Body::Tick(Tick {
            at: at(0, 12, 0),
            verdicts: vec![Verdict {
                agent: "reed".into(),
                attempt: act(12, "Draw the boat."),
                result: result.clone(),
                missed: vec![],
            }],
            sights: vec![],
            encounters: vec![],
        });
        let life = fold(
            &s,
            &[
                ("life/reed/0/wake".into(), at(0, 7, 30), wake.clone()),
                ("tick/1".into(), at(0, 12, 0), tick),
            ],
        );
        let news = life.unweighed.get("reed").cloned().unwrap_or_default();
        assert_eq!(!news.is_empty(), asked, "{result:?}");
        let told = life.known["reed"]
            .iter()
            .any(|k| news.contains(&k.seq) && k.what.ends_with(": Draw the boat."));
        assert_eq!(told, asked, "{result:?}");
    }
}

#[test]
fn a_date_cut_short_still_collides_like_a_whole_one() {
    const M: Ms = 60_000;
    let s = setting();
    let agents = ["reed".to_owned(), "kite".to_owned()];
    let step = |from: Ms, to: Ms, plan: Option<&str>| Attempt {
        at: MIDNIGHT + from * M,
        until: MIDNIGHT + to * M,
        place: "pier".into(),
        what: "Draw.".into(),
        with: vec![],
        plan: plan.map(Into::into),
    };
    for (until, new, both) in [(855, 870, false), (900, 870, false), (855, 900, true)] {
        let mut life = Life::start(&s);
        let day = DayState {
            day: 0,
            awake: true,
            until: MIDNIGHT + 1380 * M,
            tries: vec![step(840, until, Some("old")), step(1000, 1030, None)],
        };
        life.days.insert("reed".into(), day);
        let next = Next {
            at: MIDNIGHT + new * M,
            place: "pier".into(),
            what: "Read.".into(),
        };
        let now = MIDNIGHT + 720 * M;
        super::schedule(&mut life, (&s, now), &agents, "reed", "new", &next);
        let tries = &life.days["reed"].tries;
        let old = tries.iter().any(|a| a.plan.as_deref() == Some("old"));
        assert_eq!(old, both, "{until} {new}");
    }
}
