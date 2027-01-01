// SPDX-License-Identifier: AGPL-3.0-only
pub mod seat;
use crate::*;
use psys_outlets::{At, Json, Owner, commit::*, run::*, seat_test::block};
use seat::Seat;
use std::sync::Arc;

pub const HOUR: u64 = 3_600_000;
pub const END: At = At(21 * HOUR);
pub fn owner() -> Owner {
    Owner::new("archive", "visitor", "world").unwrap()
}
pub fn plan() -> Vec<Activity> {
    let reed = Participant {
        agent_id: "reed".into(),
        place: "blue table".into(),
        free: true,
    };
    let kite = Participant {
        agent_id: "kite".into(),
        place: "blue table".into(),
        free: true,
    };
    vec![
        Activity::Journal(Day {
            name: "watch".into(),
            agent: reed.clone(),
            slots: vec![At(15 * HOUR)],
            close: END,
            observations: vec![],
            basis: vec![],
        }),
        Activity::Meet(Meeting {
            at: At(9 * HOUR),
            place: "blue table".into(),
            topic: "Compare a smudged tide chart with tide marks.".into(),
            participants: [reed, kite],
            basis: vec![],
        }),
    ]
}
/// Voices that count how often a scene asked for them and told them its end.
pub struct Told {
    pub voices: Vec<Voice>,
    pub read: std::sync::Mutex<Vec<Scene>>,
    pub ended: std::sync::Mutex<Vec<Ended>>,
}
impl Told {
    pub fn new(people: &[(&str, &str)]) -> Arc<Self> {
        Self::with(people, true)
    }
    pub fn with(people: &[(&str, &str)], familiar: bool) -> Arc<Self> {
        let voice = |(id, perspective): &(&str, &str)| Voice {
            agent: (*id).into(),
            perspective: (*perspective).into(),
            tone: format!("{id}-tone"),
            toward: [(
                "other".into(),
                Toward {
                    closeness: Some(format!("{id}-closeness")),
                    spoke: Some(format!("{id}-spoke")),
                    at_work: familiar.then(|| format!("{id}-at-work")),
                },
            )]
            .into(),
            sources: vec![],
            feelings: vec![],
        };
        Arc::new(Self {
            voices: people.iter().map(voice).collect(),
            read: Default::default(),
            ended: Default::default(),
        })
    }
}
impl Voices for Told {
    fn read<'a>(
        &'a self,
        scene: &'a Scene,
    ) -> psys_outlets::BoxFuture<'a, Result<Vec<Voice>, WorkerError>> {
        self.read.lock().unwrap().push(scene.clone());
        Box::pin(async { Ok(self.voices.clone()) })
    }
    fn ended<'a>(
        &'a self,
        ended: &'a Ended,
    ) -> psys_outlets::BoxFuture<'a, Result<(), WorkerError>> {
        self.ended.lock().unwrap().push(ended.clone());
        Box::pin(async { Ok(()) })
    }
}
pub fn world(seat: &Seat) -> World {
    let mut w = World::new(
        Schedule::new(owner(), plan()).unwrap(),
        Arc::new(seat.clone()),
        "scripted".into(),
    );
    if seat.0.ends_with("two") {
        w.extract = super::two_calls;
    }
    w
}
pub fn next(seat: &Seat) -> Todo {
    block(world(seat).next(&owner(), END)).unwrap().unwrap()
}
pub fn step(todo: &Todo) -> &Step {
    match todo {
        Todo::Ready(s, _) | Todo::Ask(s, _) => s,
    }
}
pub fn claim(seat: &Seat, todo: &Todo, now: u64) -> Claim {
    let Claimed::Yours(c) = block(seat.claim(step(todo).clone(), At(now), 10, 3)).unwrap() else {
        panic!("claim denied")
    };
    c
}
pub fn answer(s: &Step) -> Json {
    Json(match s.key.0.as_str() {
        "meet/kite+reed@32400000/1"=>r#"{"event":"Reed laid the tide chart on the blue table."}"#,
        "meet/kite+reed@32400000/2"=>r#"{"event":"Kite traced the shifted coast along the edge."}"#,
        "meet/kite+reed@32400000/close"=>r#"{"summary":"The agents compared charts.","participant_views":[{"agent_id":"reed","view":"A tide mark was missing."},{"agent_id":"kite","view":"The coast had shifted."}],"peer_updates":[{"agent_id":"reed","peer_agent_id":"kite","effect":"closer","note":"Careful eye."},{"agent_id":"kite","peer_agent_id":"reed","effect":"neutral","note":"Quiet precision."}],"agreement":null,"tags":["chart"]}"#,
        "day/reed/named/watch/54000000"=>r#"{"cause":"chart","summary":"Reed marked the gap.","detail":"The faded ink was clear in the afternoon.","made_from":["record:4@1"],"post":{"who":"reed","text":"A recovered tide mark."}}"#,
        "day/reed/named/watch/close"=>r#"{"cause":"day","summary":"Reed finished the tide record.","detail":"A missing mark surfaced.","made_from":["record:5@1"]}"#,
        k=>panic!("unexpected key {k}")
    }.into())
}
pub fn propose(seat: &Seat, todo: Todo) -> Vec<Proposal> {
    match todo {
        Todo::Ready(_, p) => p,
        Todo::Ask(s, q) => world(seat)
            .read(
                &s,
                &[Asked {
                    run: &q.first,
                    answer: &answer(&s),
                }],
            )
            .unwrap(),
    }
}
pub fn advance(seat: &Seat, now: u64) -> u64 {
    let todo = next(seat);
    let c = claim(seat, &todo, now);
    let p = propose(seat, todo);
    let Committed::Written(seq) = block(seat.commit(c, p)).unwrap() else {
        panic!("commit failed")
    };
    let [seq]: [u64; 1] = seq.try_into().unwrap();
    seq
}
