// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::life::{Living, body, book::tests::Pages, support::*};
use psys_outlets::{
    At, Json,
    commit::Record,
    run::{Asked, Todo, Worker},
    seat_test::block,
};
use serde_json::json;
use std::sync::{Arc, Mutex};

const NOON: Ms = MIDNIGHT + 12 * HOUR;

#[derive(Default)]
struct Voice {
    calls: Mutex<bool>,
    said: Mutex<Vec<(u32, Said)>>,
}

impl Voice {
    fn say(&self, n: u32, text: &str, leaves: bool) {
        let said = Said::new(text, None, leaves).unwrap();
        self.said.lock().unwrap().push((n, said));
    }
}

impl Guest for Voice {
    fn visits(&self) -> Option<(AgentId, AgentId)> {
        self.calls
            .lock()
            .unwrap()
            .then(|| ("wren".into(), "reed".into()))
    }
    fn says(&self, _: &str, n: u32) -> Option<Said> {
        let said = self.said.lock().unwrap();
        said.iter().find(|(m, _)| *m == n).map(|(_, s)| s.clone())
    }
}

/// Only reed lives here, awake until the evening. Wren comes from outside.
struct Harbour {
    setting: Setting,
    seat: Pages,
    voice: Arc<Voice>,
    kinds: Vec<&'static str>,
}

impl Harbour {
    fn new() -> Self {
        let mut setting = setting();
        setting.cast.retain(|p| p.id == "reed");
        setting.ties.clear();
        setting.seeds.clear();
        let mut wren = setting.cast[0].clone();
        wren.id = "wren".into();
        wren.name = "Wren".into();
        wren.outside = true;
        setting.cast.push(wren);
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
        Self {
            seat: Pages {
                rows: vec![record(1, "life/reed/0/wake", at(0, 7, 30), &wake)],
                done: vec![1],
                ..Pages::default()
            },
            setting,
            voice: Arc::default(),
            kinds: vec![],
        }
    }

    /// Every step starts over from the records, as after a restart.
    fn living(&self) -> Living {
        Living::new(self.setting.clone(), Arc::new(self.seat.clone()))
            .unwrap()
            .with_guest(self.voice.clone())
    }

    fn life(&self) -> Life {
        block(self.living().life()).unwrap()
    }

    /// Commits everything due at `now`. Reed answers each question alike.
    fn run(&mut self, now: Ms) {
        loop {
            let living = self.living();
            let Some(todo) = block(living.next(&self.setting.owner, At(now))).unwrap() else {
                return;
            };
            let (step, proposals) = match todo {
                Todo::Ready(step, proposals) => (step, proposals),
                Todo::Ask(step, runs) => {
                    let answers: Vec<_> = runs.iter().map(|run| Json(reply(&run.lane.0))).collect();
                    self.kinds.extend(runs.iter().map(|_| "asked"));
                    let asked: Vec<_> = runs
                        .iter()
                        .zip(&answers)
                        .map(|(run, answer)| Asked { run, answer })
                        .collect();
                    let read = living.read(&step, &asked).unwrap();
                    (step, read)
                }
            };
            let seq = self.seat.done.len() as Seq + 1;
            let [proposal] = <[_; 1]>::try_from(proposals).unwrap();
            let written = Record {
                seq,
                engine: step.engine,
                owner: step.owner,
                key: step.key,
                proposal,
            };
            self.kinds.push(match body(&written).unwrap().unwrap() {
                Body::Tick(_) => "tick",
                Body::Open(_) => "open",
                Body::Turn(_) => "turn",
                Body::Close(_) => "close",
                Body::Gap(_) => "gap",
                _ => "day",
            });
            self.seat.rows.push(written);
            self.seat.done.push(seq);
            if self.kinds.last() == Some(&"open") {
                *self.voice.calls.lock().unwrap() = false;
            }
        }
    }
}

fn reply(lane: &str) -> String {
    match lane {
        l if l.contains("turn") => json!({"say":"Morning.","does":null,"offer":null,
            "answer":null,"mentions":[],"leaves":false}),
        l if l.contains("witness") => json!({"what":"They greeted each other."}),
        l if l.contains("side") => {
            json!({"manner":null,"told":[],"heard":[],"matters":{"held":[],"new":[]}})
        }
        _ => json!({"tries":[],"plans":[],"comments":[]}),
    }
    .to_string()
}

#[test]
fn a_guest_speaks_turn_by_turn_and_only_the_resident_asks_a_model() {
    let mut harbour = Harbour::new();
    harbour.run(NOON);
    assert!(harbour.kinds.is_empty(), "a guest has no day of their own");
    assert!(!harbour.life().days.contains_key("wren"));

    *harbour.voice.calls.lock().unwrap() = true;
    harbour.run(NOON);
    assert_eq!(harbour.kinds, ["tick", "open"]);
    let life = harbour.life();
    let running = life.meeting.as_ref().unwrap();
    assert_eq!(running.open.encounter.why, Meaning::First);
    let (meeting, n, left) = harbour.living().awaits(&life).unwrap();
    assert_eq!((&meeting, n, left), (&running.open.meeting, 1, 20));
    // Nothing goes on by itself, and the wait does not spin.
    harbour.run(NOON + HOUR);
    assert_eq!(harbour.kinds.len(), 2);
    let wake = block(harbour.living().wake_at(&harbour.setting.owner, At(NOON))).unwrap();
    let grace = harbour.setting.rules.grace_ms;
    assert_eq!(wake, Some(At(NOON + grace + 1)));

    harbour.kinds.clear();
    harbour.voice.say(1, "Hello,\n I am  Wren.", false);
    harbour.run(NOON);
    assert_eq!(harbour.kinds, ["turn", "asked", "turn"]);
    let life = harbour.life();
    let turns = &life.meeting.as_ref().unwrap().turns;
    assert_eq!(turns[0].words.as_ref().unwrap().say, "Hello, I am Wren.");
    assert_eq!(turns[1].agent, "reed");

    harbour.kinds.clear();
    harbour.voice.say(3, "", false);
    harbour.voice.say(5, "Bye.", true);
    harbour.run(NOON);
    // The witness and reed look back. Nobody asks wren.
    let end = ["asked", "turn", "asked", "asked", "close"];
    assert_eq!(harbour.kinds[..4], ["turn", "asked", "turn", "turn"]);
    assert_eq!(harbour.kinds[4..9], end);
    let life = harbour.life();
    assert!(life.meeting.is_none());
    let close = harbour.seat.rows.iter().find_map(|r| match body(r) {
        Ok(Some(Body::Close(c))) => Some(c),
        _ => None,
    });
    let close = close.unwrap();
    assert_eq!(close.ending, Ending::Left);
    assert_eq!(close.what.as_deref(), Some("They greeted each other."));
    assert_eq!(close.sides.len(), 1);
    assert_eq!(close.sides[0].agent, "reed");
}

#[test]
fn a_guest_who_never_speaks_again_is_gone_after_the_grace_period() {
    let mut harbour = Harbour::new();
    *harbour.voice.calls.lock().unwrap() = true;
    harbour.run(NOON);
    let grace = harbour.setting.rules.grace_ms;
    harbour.run(NOON + grace);
    assert_eq!(harbour.kinds, ["tick", "open"]);
    harbour.run(NOON + grace + 1);
    assert!(harbour.kinds.contains(&"close") && !harbour.kinds.contains(&"gap"));
    assert!(harbour.life().meeting.is_none());
}

#[test]
fn a_call_says_why_it_cannot_be() {
    let harbour = Harbour::new();
    let (living, life) = (harbour.living(), harbour.life());
    let call = |visitor, resident, now| living.receives(&life, At(now), visitor, resident);
    assert_eq!(call("wren", "reed", NOON), Ok(()));
    assert!(call("reed", "wren", NOON).unwrap_err().contains("outside"));
    assert!(call("wren", "wren", NOON).unwrap_err().contains("nobody"));
    assert!(call("wren", "ghost", NOON).unwrap_err().contains("nobody"));
    let mut asleep = life.clone();
    asleep.days.get_mut("reed").unwrap().awake = false;
    assert_eq!(
        living.receives(&asleep, At(NOON), "wren", "reed"),
        Err("they are asleep")
    );
    assert!(Said::new(&"a".repeat(2049), None, false).is_err());
}
