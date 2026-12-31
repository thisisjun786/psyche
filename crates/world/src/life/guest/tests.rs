// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::life::{Living, body, book::tests::Pages, support::*};
use psys_outlets::{
    At, Json,
    commit::Record,
    run::{Asked, Todo, Worker},
    seat_test::block,
};
use serde_json::{Value, json};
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
    /// Answers in place of [`reply`], from the lane and the input of a request.
    script: fn(&str, &Value) -> Option<Value>,
    /// The instructions and input of every request so far.
    requests: Vec<(String, String, Value)>,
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
            script: |_, _| None,
            requests: vec![],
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
                    let answers: Vec<_> = runs
                        .iter()
                        .map(|run| {
                            let (lane, input) = (&run.lane.0, serde_json::from_str(&run.input));
                            let input: Value = input.unwrap();
                            let scripted = (self.script)(lane, &input);
                            let asked = (lane.clone(), run.instructions.clone(), input);
                            self.requests.push(asked);
                            Json(scripted.map_or_else(|| reply(lane), |v| v.to_string()))
                        })
                        .collect();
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

impl Harbour {
    /// Lives on hour by hour, so that every day and night comes at its own time.
    fn live(&mut self, from: Ms, to: Ms) {
        let mut now = from;
        while now < to {
            now += HOUR;
            self.run(now);
        }
    }

    /// Wren calls at `now` and speaks the odd lines. The last of them ends the talk.
    fn visit(&mut self, now: Ms, lines: &[&str]) -> Close {
        self.requests.clear();
        self.voice.said.lock().unwrap().clear();
        for (i, line) in lines.iter().enumerate() {
            let n = u32::try_from(i).unwrap() * 2 + 1;
            self.voice.say(n, line, i + 1 == lines.len());
        }
        *self.voice.calls.lock().unwrap() = true;
        self.run(now);
        assert!(self.life().meeting.is_none());
        let mut closes = self.seat.rows.iter().filter_map(|r| match body(r) {
            Ok(Some(Body::Close(c))) => Some(c),
            _ => None,
        });
        closes.next_back().unwrap()
    }

    /// The instructions and input of the first request on this lane since the last visit began.
    fn asked(&self, lane: &str) -> (&str, &Value) {
        let mut all = self.requests.iter();
        let (_, told, input) = all.find(|(l, ..)| l.contains(lane)).unwrap();
        (told, input)
    }
}

fn days(lane: &str, input: &Value) -> Option<Value> {
    if !lane.contains("life_day") {
        return None;
    }
    Some(if input["ticks"].is_array() {
        json!({"went":[],"summary":"Mended nets.","post":null,"matters":{"held":[],"new":[]}})
    } else {
        json!({"tries":[{"at":"20:00","until":"21:00","place":"pier","what":"Mends a net.","with":[]}],
            "plans":[],"comments":[]})
    })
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

const PRICE: &str = "Wren pays Reed 250 crowns for the skiff by Friday.";
const NOTE: &str = "I asked 300 crowns for the skiff. Wren put forward 250 and I said yes.";

/// Wren offers 250 against Reed's 300, promises word by tomorrow and asks for the oars.
fn haggle(lane: &str, input: &Value) -> Option<Value> {
    if lane.contains("witness") && input["terms"] == json!([]) {
        return Some(
            json!({"what":"Reed asked 300 crowns and took the 250 that Wren offered.",
        "terms":{"held":[{"plan":"nothing","line":3,"now":"kept"}],"new":[
            {"line":3,"yes":4,"promise":false,"what":PRICE},
            {"line":5,"yes":null,"promise":true,"what":"Wren sends word by five tomorrow."},
            {"line":5,"yes":5,"promise":false,"what":"Reed adds the oars for 20 crowns."},
            {"line":5,"yes":2,"promise":false,"what":PRICE},
            {"line":40,"yes":null,"promise":true,"what":"Somebody mends the sail."}]}}),
        );
    }
    if lane.contains("side") && input["scene"]["turns"][2]["words"]["say"] == "250, by Friday." {
        return Some(
            json!({"manner":null,"told":[NOTE],"heard":[],"matters":{"held":[],"new":[]}}),
        );
    }
    days(lane, input)
}

const HAGGLE: [&str; 4] = [
    "How much for the skiff?",
    "250, by Friday.",
    "I will send word by five tomorrow. Would you add the oars for 20?",
    "Bye.",
];

#[test]
fn what_a_guest_and_a_resident_agree_on_is_kept_with_who_offered_it() {
    let mut harbour = Harbour::new();
    harbour.script = haggle;
    let close = harbour.visit(NOON, &HAGGLE);
    // The model named lines. Whose they are comes from the turns.
    let shown = |offers: &[Offer]| -> Vec<_> {
        let all = offers.iter().map(|o| {
            let b = o.basis.as_ref().unwrap();
            (o.aim.clone(), b.by.clone(), b.line, b.yes)
        });
        all.collect()
    };
    let wren = |what: &str, line, yes| (what.to_owned(), "wren".to_owned(), line, yes);
    assert_eq!(
        shown(&close.agreed),
        [
            wren(PRICE, 3, Some(4)),
            wren("Wren sends word by five tomorrow.", 5, None)
        ]
    );
    // Nobody can say yes to their own offer, so this one is only put forward.
    let oars = "Reed adds the oars for 20 crowns.";
    assert_eq!(shown(&close.proposed), [wren(oars, 5, None)]);
    let life = harbour.life();
    assert_eq!(life.plans.len(), 3);
    assert!(life.plans.values().all(|p| p.by.as_deref() == Some("wren")));
    assert!(life.matters.is_empty(), "an agreement is no matter");
    let (told, _) = harbour.asked("side");
    assert!(told.contains("Never add it as a matter."));

    // Two nights later all of it is still there, and in the talk with the same guest.
    harbour.live(NOON, at(3, 12, 0));
    let mut mornings = harbour
        .requests
        .iter()
        .filter(|(_, _, i)| i["here"].is_string());
    let (_, told, morning) = mornings.next_back().unwrap();
    let plans = morning["plans"].as_object().unwrap();
    assert_eq!(plans.len(), 2, "what nobody accepted binds nobody");
    assert!(plans.values().all(|p| p["by"] == "wren"));
    assert!(told.contains("It stands until it is done or you two settle it"));
    // Alone they can let it go, but never set a date that the guest knows nothing of.
    assert_eq!(morning["plan_moves"]["next"], json!([]));
    let drop = morning["plan_moves"]["drop"].as_array().unwrap();
    assert!(drop.iter().eq(plans.keys()));

    harbour.visit(at(3, 12, 0), &["About the skiff.", "Good.", "Bye."]);
    let (told, input) = harbour.asked("turn");
    assert!(told.contains("An amount, limit or promise that was yours is still yours"));
    assert_eq!(input["told"][0]["told"], json!([NOTE]));
    assert_eq!(input["told"][0]["at"], harbour.setting.stamp(NOON));
    let state = |what: &str| {
        let plans = input["plans"].as_array().unwrap();
        let plan = plans
            .iter()
            .find(|p| p["aim"].as_str().unwrap().starts_with(what));
        let plan = plan.unwrap();
        assert_eq!(plan["by"], "wren");
        plan["state"].clone()
    };
    assert_eq!(
        [state(PRICE), state("Wren sends"), state(oars)],
        ["open", "open", "proposed"]
    );
    // "Tomorrow" goes with the day it was said.
    assert!(
        input["plans"]
            .to_string()
            .contains(&harbour.setting.stamp(NOON))
    );
    let (_, seen) = harbour.asked("witness");
    assert_eq!(seen["terms"].as_array().unwrap().len(), 3);
}

#[test]
fn what_a_guest_settles_later_is_over_and_a_late_yes_makes_it_stand() {
    let mut harbour = Harbour::new();
    harbour.script = haggle;
    harbour.visit(NOON, &HAGGLE);
    harbour.script = |lane, input| {
        let terms = input["terms"]
            .as_array()
            .filter(|_| lane.contains("witness"));
        let Some(terms) = terms else {
            return days(lane, input);
        };
        let held: Vec<_> = terms
            .iter()
            .map(|t| {
                let what = t["what"].as_str().unwrap();
                let (now, line) = match what {
                    w if w.contains("250") => ("kept", 1),
                    // Wren put it forward, so only Reed's line can accept it.
                    w if w.contains("oars") => ("agreed", if t["by"] == "wren" { 2 } else { 1 }),
                    _ => ("over", 90),
                };
                json!({"plan":t["plan"],"line":line,"now":now})
            })
            .collect();
        Some(json!({"what":"Wren paid Reed.","terms":{"held":held,"new":[]}}))
    };
    let close = harbour.visit(at(0, 15, 0), &["Here are the 250.", "Bye."]);
    assert_eq!(close.agreed.len(), 2);
    let life = harbour.life();
    let state = |what: &str| {
        let mut plans = life.plans.values();
        plans.find(|p| p.aim.contains(what)).unwrap().state
    };
    assert_eq!(state("250"), PlanState::Done);
    assert_eq!(state("oars"), PlanState::Open);
    // A line that nobody spoke settles nothing.
    assert_eq!(state("word by five"), PlanState::Open);
}

#[test]
fn nobody_accepts_their_own_offer_in_a_later_talk() {
    let mut harbour = Harbour::new();
    harbour.script = haggle;
    harbour.visit(NOON, &HAGGLE);
    harbour.script = |lane, input| {
        let terms = input["terms"]
            .as_array()
            .filter(|_| lane.contains("witness"));
        let Some(terms) = terms else {
            return days(lane, input);
        };
        let held: Vec<_> = terms
            .iter()
            .map(|t| json!({"plan":t["plan"],"line":1,"now":"agreed"}))
            .collect();
        Some(json!({"what":"Wren asked again.","terms":{"held":held,"new":[]}}))
    };
    let close = harbour.visit(at(0, 15, 0), &["So the oars are settled.", "Bye."]);
    assert!(close.agreed.is_empty());
    let life = harbour.life();
    let oars = life.plans.values().find(|p| p.aim.contains("oars"));
    assert_eq!(oars.unwrap().state, PlanState::Proposed);
}

#[test]
fn a_line_a_guest_takes_back_takes_what_rests_on_it() {
    let mut harbour = Harbour::new();
    harbour.script = haggle;
    harbour.visit(NOON, &HAGGLE);
    let turn = |r: &Record, n: u32| matches!(body(r), Ok(Some(Body::Turn(t))) if t.n == n);
    for (gone, left) in [(3, 2), (4, 2), (5, 1), (1, 3), (8, 3)] {
        let mut rows = harbour.seat.rows.clone();
        rows.retain(|r| !turn(r, gone));
        let mut life = Life::start(&harbour.setting);
        for row in &rows {
            life.apply(&harbour.setting, row).unwrap();
        }
        assert_eq!(life.plans.len(), left, "without line {gone}");
        // What reed noted may hold that line too.
        assert!(life.told.is_empty(), "without line {gone}");
    }
}

#[test]
fn no_secret_is_kept_with_what_a_guest_was_offered() {
    const SECRET: &str = "Reed forged the tide records for a whole winter.";
    let mut harbour = Harbour::new();
    let reed = harbour.setting.cast.iter_mut().find(|p| p.id == "reed");
    reed.unwrap().secrets = vec![SECRET.into()];
    harbour.script = |lane, input| match lane {
        l if l.contains("witness") => Some(json!({"what":"They spoke.","terms":{"held":[],"new":[
            {"line":1,"yes":2,"promise":false,
                "what":"Wren keeps quiet that Reed forged the tide records."},
            {"line":1,"yes":2,"promise":false,"what":"Wren brings two lamps."}]}})),
        l if l.contains("side") => Some(json!({"manner":null,"told":[
            "I never said that I forged the tide records for a whole winter.","I took two lamps."],
            "heard":[],"matters":{"held":[],"new":[]}})),
        _ => days(lane, input),
    };
    let close = harbour.visit(NOON, &["Two lamps for you.", "Bye."]);
    assert_eq!(close.agreed.len(), 1);
    assert_eq!(close.sides[0].told, ["I took two lamps."]);
    harbour.visit(at(0, 15, 0), &["Hello again.", "Bye."]);
    let kept = harbour.life();
    let kept = json!([kept.plans, kept.told]).to_string();
    assert!(kept.contains("two lamps") && !kept.contains("forged"));
}

#[test]
fn what_is_refused_or_withdrawn_in_the_same_talk_is_not_brought_up_again() {
    let mut harbour = Harbour::new();
    harbour.script = |lane, input| {
        if !lane.contains("witness") {
            return days(lane, input);
        }
        let new = |line: u32, ended: Value, promise: bool, what: &str| json!({"line":line,"yes":null,"ended":ended,"promise":promise,"what":what});
        Some(json!({"what":"They spoke.","terms":{"held":[],"new":[
            new(1, json!(2), false, "Reed lends Wren the skiff."),
            new(3, json!(5), true, "Wren mends the net."),
            // It cannot end before it began, or in a line that nobody spoke.
            new(5, json!(4), true, "Wren brings two lamps."),
            new(5, json!(40), false, "Reed adds a rope.")]}}))
    };
    let lines = [
        "Lend me the skiff?",
        "I will mend the net.",
        "No, two lamps instead.",
        "Bye.",
    ];
    let close = harbour.visit(NOON, &lines);
    let aims = |offers: &[Offer]| -> Vec<_> { offers.iter().map(|o| o.aim.clone()).collect() };
    assert_eq!(aims(&close.agreed), ["Wren brings two lamps."]);
    assert_eq!(aims(&close.proposed), ["Reed adds a rope."]);
}

#[test]
fn a_promise_outlives_the_thanks_for_it_and_every_open_offer_comes_back() {
    let mut harbour = Harbour::new();
    harbour.script = |lane, input| {
        let seen = input["terms"]
            .as_array()
            .filter(|_| lane.contains("witness"));
        let Some(seen) = seen else {
            return days(lane, input);
        };
        let mut new: Vec<_> = (0..6)
            .map(|n| {
                let what = format!("Reed sells Wren lot {} for 5 crowns.", seen.len() + n);
                json!({"line":1,"yes":null,"ended":null,"promise":false,"what":what})
            })
            .collect();
        if seen.is_empty() {
            new.push(json!({"line":1,"yes":2,"ended":null,"promise":true,"what":"Wren writes."}));
        }
        Some(json!({"what":"They spoke.","terms":{"held":[],"new":new}}))
    };
    let close = harbour.visit(NOON, &["I will write. Any lots to sell?", "Bye."]);
    assert_eq!(close.agreed[0].basis.as_ref().unwrap().yes, None);
    let mut life = Life::start(&harbour.setting);
    for row in &harbour.seat.rows {
        if !matches!(body(row), Ok(Some(Body::Turn(t))) if t.n == 2) {
            life.apply(&harbour.setting, row).unwrap();
        }
    }
    assert!(life.plans.values().any(|p| p.aim == "Wren writes."));

    harbour.visit(at(0, 15, 0), &["More lots?", "Bye."]);
    harbour.visit(at(0, 17, 0), &["Which lots again?", "Bye."]);
    let (_, input) = harbour.asked("turn");
    let plans = input["plans"].as_array().unwrap().iter();
    assert_eq!(plans.filter(|p| p["state"] == "proposed").count(), 12);
}
