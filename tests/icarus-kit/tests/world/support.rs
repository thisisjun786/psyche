// SPDX-License-Identifier: AGPL-3.0-only
use psyche_outlets::wire::{affinity, wire};
use psyche_outlets::{
    At, BoxFuture, Cancel, Owner,
    commit::{Commit, Committed, Record, RecordReader},
    model::*,
    run::Worker,
};
use psyche_runtime::{
    drive::{Driver, Outcome, Runner, seat::FileSeat},
    host::private::PrivateHost,
};
use psyche_world::{Activity, Day, Meeting, Participant, Schedule, World};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Bound::{Excluded, Unbounded},
    path::{Path, PathBuf},
    sync::Arc,
};

pub const HOUR: u64 = 3_600_000;
pub const DAY: u64 = 24 * HOUR;
/// Midnight of the first day in the village.
pub const START: u64 = 20_800 * DAY;
pub const VILLAGERS: [&str; 4] = ["kite", "moss", "reed", "wren"];

pub fn owner() -> Owner {
    Owner::new("village", "visitor", "world").unwrap()
}

fn villager(id: &str) -> Participant {
    Participant {
        agent_id: id.into(),
        character: format!("{id} keeps the harbour records."),
        place: "pier".into(),
        free: true,
        stance: "curious".into(),
    }
}

/// Four villagers write twice a day and sleep at 22:30. At 13:00 they meet in
/// two pairs, and the pairs change from day to day.
pub fn plan(days: u64) -> Vec<Activity> {
    let mut plan = Vec::new();
    for day in 0..days {
        let at = |hour: u64| At(START + day * DAY + hour * HOUR);
        for id in VILLAGERS {
            plan.push(Activity::Journal(Day {
                name: format!("day-{day}"),
                agent: villager(id),
                slots: vec![at(10), at(16)],
                close: At(at(22).0 + HOUR / 2),
                observations: vec![],
                basis: vec![],
            }));
        }
        let [a, b, c, d] = VILLAGERS;
        let pairs = match day % 3 {
            0 => [[a, b], [c, d]],
            1 => [[a, c], [b, d]],
            _ => [[a, d], [b, c]],
        };
        for pair in pairs {
            plan.push(Activity::Meet(Meeting {
                at: at(13),
                place: "pier".into(),
                topic: "The tide table.".into(),
                participants: pair.map(villager),
                basis: vec![],
            }));
        }
    }
    plan
}

/// One valid answer for any World request. Its text names the moment, so no
/// two answers share a passage.
pub fn tell(input: &Value) -> Value {
    let key = input["step"].as_str().unwrap();
    let at = &input["occurred_at"];
    if !key.starts_with("meet/") {
        let id = input["agent"]["agent_id"].as_str().unwrap();
        return json!({
            "cause": "tide", "summary": format!("{id} logged {at}."),
            "detail": format!("{id} saw mark {at}."), "made_from": [], "post": null
        });
    }
    let Some(prefix) = key.strip_suffix("/close") else {
        return json!({"event": format!("Chart {key} was opened."), "post": null});
    };
    let ids: Vec<_> = input["participants"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["agent_id"].as_str().unwrap())
        .collect();
    let [a, b] = ids[..] else {
        panic!("a meeting of two")
    };
    let view = |id| json!({"agent_id": id, "view": format!("{id} trusted {prefix}.")});
    let update = |id, peer| {
        json!({"agent_id": id, "peer_agent_id": peer, "effect": "closer",
            "note": format!("{id} thanked {peer} {at}.")})
    };
    json!({
        "summary": format!("Meeting {prefix} ended."), "agreement": null,
        "mood_shift": null, "tags": [], "post": null,
        "participant_views": [view(a), view(b)],
        "peer_updates": [update(a, b), update(b, a)]
    })
}

pub fn render(request: &Request) -> Result<Wire, ModelError> {
    wire(
        request,
        Format::Messages,
        &affinity(request, b"village-tests"),
    )
}

/// The World input inside a rendered request.
pub fn input(wire: &Wire) -> Value {
    let body: Value = serde_json::from_slice(&wire.bytes).unwrap();
    serde_json::from_str(body["messages"][0]["content"][0]["text"].as_str().unwrap()).unwrap()
}

pub struct Reply(std::vec::IntoIter<Piece>);

impl Reply {
    pub fn new(answer: &Value) -> Self {
        Self(vec![Piece::Text(answer.to_string()), Piece::End(Stop::Done)].into_iter())
    }
}

impl Answering for Reply {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async { self.0.next().map(Ok) })
    }
}

/// Answers every request at once with `tell`.
pub struct Storyteller;

impl Model for Storyteller {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        render(request)
    }
    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async { Ok(Box::new(Reply::new(&tell(&input(wire)))) as Box<dyn Answering>) })
    }
}

/// A village in a directory. Every wake opens the seat and builds the worker
/// again, as a restarted process would.
pub struct Village {
    home: PathBuf,
    pub plan: Vec<Activity>,
    pub host: PrivateHost,
}

impl Village {
    pub async fn open(home: &Path, plan: Vec<Activity>, model: Arc<dyn Model>) -> Self {
        let village = Self {
            home: home.into(),
            plan,
            host: PrivateHost::new(model, 4096),
        };
        village.seat().start("world").await.unwrap();
        village
    }

    pub fn seat(&self) -> Arc<FileSeat> {
        Arc::new(FileSeat::open(self.home.join("seat")).unwrap())
    }

    pub async fn wake(&self, now: At) -> Outcome {
        let seat = self.seat();
        let schedule = Schedule::new(owner(), self.plan.clone()).unwrap();
        let world = World::new(schedule, seat.clone(), "script".into());
        Driver {
            seat,
            host: Runner::Private(&self.host),
            owner: &owner(),
            hold_ms: 1000,
            max_tries: 3,
        }
        .work(&world, now, &Cancel::default())
        .await
        .outcome
    }

    /// Wake until nothing is due and return the number of finished steps.
    pub async fn settle(&self, now: At) -> usize {
        let mut steps = 0;
        loop {
            match self.wake(now).await {
                Outcome::Committed(Committed::Written(_)) => steps += 1,
                Outcome::Quiet => return steps,
                other => panic!("step {steps} at {now:?}: {other:?}"),
            }
        }
    }

    /// Settle at each planned moment up to and including `until`, in order.
    /// The worker has to ask for each of them by itself.
    pub async fn live(&self, until: At) -> usize {
        let planned: BTreeSet<_> = self
            .plan
            .iter()
            .flat_map(|item| match item {
                Activity::Meet(m) => vec![m.at],
                Activity::Journal(d) => [d.slots.as_slice(), &[d.close]].concat(),
            })
            .collect();
        let world = World::new(
            Schedule::new(owner(), self.plan.clone()).unwrap(),
            self.seat(),
            "script".into(),
        );
        let mut steps = 0;
        for now in planned.range(..=until) {
            steps += self.settle(*now).await;
            let next = planned.range((Excluded(now), Unbounded)).next().copied();
            assert_eq!(world.wake_at(&owner(), *now).await.unwrap(), next);
        }
        steps
    }

    pub async fn records(&self) -> Vec<Record> {
        self.seat()
            .read("world", &owner(), 0, usize::MAX)
            .await
            .unwrap()
    }
}

fn body(record: &Record) -> Value {
    serde_json::from_str(&record.proposal.body.0).unwrap()
}

/// What cannot all be true in one world. Empty for a sound ledger.
pub fn contradictions(records: &[Record]) -> Vec<String> {
    let mut found = Vec::new();
    let mut keys = BTreeSet::new();
    let mut places: BTreeMap<(String, u64), String> = BTreeMap::new();
    let mut open = BTreeSet::new();
    for record in records {
        let key = record.key.0.as_str();
        let body = body(record);
        if !keys.insert(key) {
            found.push(format!("{key} happened twice"));
        }
        let meeting = key.strip_prefix("meet/").and_then(|k| k.rsplit_once('/'));
        match (record.proposal.kind.as_str(), meeting) {
            ("world_open", Some((id, _))) => {
                open.insert(id);
                let place = body["place"].as_str().unwrap();
                for who in body["participants"].as_array().unwrap() {
                    let who = who.as_str().unwrap().to_owned();
                    let at = record.proposal.at.0;
                    if let Some(other) = places.insert((who.clone(), at), id.into())
                        && other != id
                    {
                        found.push(format!("{who} was in {other} and {id} at {place}"));
                    }
                }
            }
            ("world_event" | "world_views", Some((id, _))) if !open.contains(id) => {
                found.push(format!("{key} without an opening"));
            }
            _ => {}
        }
        if let Some(happened) = body["occurred_at"].as_u64() {
            let early = |field: &Value| field.as_u64().is_some_and(|at| at < happened);
            if early(&body["learned_at"]) || early(&body["post"]["posted_at"]) {
                found.push(format!("{key} was known before it happened"));
            }
        }
    }
    found
}
