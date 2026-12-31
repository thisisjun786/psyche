// SPDX-License-Identifier: AGPL-3.0-only
//! A village that decides its own days, through the public `Living` worker.
use super::support::{DAY, HOUR, Reply, START, VILLAGERS, input, owner, render};
use psys_outlets::{
    At, BoxFuture, Cancel,
    commit::{Commit, Committed, Record, RecordReader},
    model::*,
    outlets::SourceRef,
    run::{CallProfile, Worker, WorkerError},
};
use psys_runtime::{
    drive::{Driver, DriverSeat, Outcome, Runner, seat::FileSeat},
    host::private::PrivateHost,
};
use psys_world::{
    Ended, Scene, Voice, Voices,
    life::{Living, News, ledger::*},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

/// Minutes between any two places, in milliseconds.
const WAY: u64 = 15 * 60_000;

/// Nobody has met. Everyone wakes at eight and sleeps at ten in the evening.
fn setting() -> Setting {
    let place = |id: &str, open: &[(u32, u32)]| Place {
        id: id.into(),
        name: id.into(),
        open: open.to_vec(),
    };
    let mut places = vec![place("cafe", &[(540, 1320)]), place("pier", &[])];
    places.extend(VILLAGERS.map(|id| place(&format!("{id}-home"), &[])));
    Setting {
        owner: owner(),
        profile: CallProfile::new("script", "low"),
        begin: START,
        utc_offset_min: 0,
        cast: VILLAGERS
            .map(|id| Character {
                id: id.into(),
                name: id.into(),
                home: format!("{id}-home"),
                knows: vec![format!("secret-{id}-key hangs behind the door.")],
                secrets: vec![format!("secret-{id}-debt was never paid.")],
                wants: vec![],
                wakes: 480,
                sleeps: 1320,
                outside: false,
            })
            .into(),
        places,
        travel_min: vec![],
        ties: vec![],
        seeds: vec![],
        promises: vec![],
        rules: Rules::default(),
    }
}

fn held(matters: &Value, over: bool) -> Vec<Value> {
    let matters = matters.as_array().expect("the matters still held");
    matters
        .iter()
        .map(|m| json!({"matter": m["id"], "over": over}))
        .collect()
}

/// Everybody walks to the pier twice a day. Whoever meets agrees to meet again
/// a day later. Anything private is marked with its owner's name.
pub fn act(input: &Value) -> Value {
    if input["sheets"].is_array() {
        return json!({"what": "They nodded at each other."});
    }
    if let Some(you) = input["you"].as_str() {
        let at = input["scene"]["at"].as_str().unwrap();
        let Some(turn) = input["turn"].as_u64() else {
            let private = |what: &str| format!("secret-{you}-{what}-{at}");
            // What stands between them at one meeting is over at the next.
            let held = held(&input["toward"]["matters"], true);
            let new: Vec<_> = held
                .is_empty()
                .then(|| json!({"toward": input["other"], "text": private("matter")}))
                .into_iter()
                .collect();
            // A way of speaking that shares the line's date would count as a quote and be dropped.
            return json!({"spoke": format!("between-{you}-{}-spoke", input["other"].as_str().unwrap()), "told": [], "heard": [],
                "matters": {"held": held, "new": new}});
        };
        let (_, time) = at.rsplit_once(' ').unwrap();
        let next = json!({"days": 1, "at": time, "place": "cafe", "what": "Lays out a chart."});
        return json!({
            "say": format!("Line {turn} of {at}."), "does": null, "mentions": [],
            "offer": (turn == 1).then(|| json!({"plan": null, "over": false, "aim": format!("Compare charts of {at}."), "next": next})),
            "answer": (turn == 2).then(|| json!({"offer": 1, "yes": true})),
            "leaves": turn == 3
        });
    }
    let Some(step) = input["step"].as_str() else {
        return json!({"what": "They compared two charts."});
    };
    let agent = input["agent"].as_str().unwrap();
    if step.ends_with("/sleep") {
        let went: Vec<_> = input["ticks"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|t| t["result"] == "went")
            .map(|t| json!({"tick": t["tick"], "text": "The water was high."}))
            .collect();
        return json!({"went": went, "summary": format!("secret-{agent}-{step}"),
            "post": format!("{agent} posted {step}."),
            "matters": {"held": held(&input["matters"], false), "new": []}});
    }
    let unanswered = input["unanswered"].as_array().unwrap();
    let plans: Vec<_> = input["plans"]
        .as_object()
        .unwrap()
        .iter()
        .filter_map(|(id, plan)| {
            if plan["kept"].as_array().is_some_and(|kept| !kept.is_empty()) {
                Some(json!({"move": "done", "plan": id}))
            } else if unanswered.contains(&json!(id)) {
                Some(json!({"move": "drop", "plan": id, "why": "The day passed."}))
            } else if plan["next"].is_object() && plan["agents"].as_array().unwrap().len() > 1 {
                // One of the two wants another day for what both agreed on.
                let next =
                    json!({"days": 2, "at": "16:00", "place": "pier", "what": "Reads the gauge."});
                Some(json!({"move": "next", "plan": id, "next": next}))
            } else {
                None
            }
        })
        .collect();
    let mut plans = plans;
    if step.contains("/again/") {
        // It takes a quarter of an hour to get anywhere else.
        let (_, now) = input["now"].as_str().unwrap().rsplit_once(' ').unwrap();
        let (hour, minute) = now.split_once(':').unwrap();
        let soon = format!("{hour}:{:02}", minute.parse::<u32>().unwrap() + 3);
        let next = json!({"days": 0, "at": soon, "place": format!("{agent}-home"), "what": "Fetches a pencil."});
        plans.push(json!({"move": "new", "purpose": "Draw.", "next": next}));
    }
    let walk = |at: &str, until: &str| json!({"at": at, "until": until, "place": "pier", "what": "Reads the gauge.", "with": []});
    // One of them comes while the others are already talking.
    let start = if agent == VILLAGERS[3] {
        "14:01"
    } else {
        "14:00"
    };
    let mut call = walk("10:00", "11:00");
    call["place"] = json!(format!("{}-home", VILLAGERS[1]));
    call["what"] = json!("Brings back a borrowed chart.");
    call["with"] = json!([VILLAGERS[0]]);
    let mut tries = vec![walk(start, "15:00"), walk("17:00", "18:00")];
    // The one sought is never at this door.
    if agent == VILLAGERS[2] {
        tries.insert(0, call);
        // A minute after waking is not enough to get there.
        tries.insert(0, walk("08:01", "08:30"));
    }
    // One goes home early, and the other calls there a minute before bedtime.
    let host = format!("{}-home", VILLAGERS[1]);
    if agent == VILLAGERS[1] {
        let mut rest = walk("21:00", "21:30");
        rest["place"] = json!(host);
        tries.push(rest);
    } else if agent == VILLAGERS[0] {
        let mut late = walk("21:59", "22:00");
        late["place"] = json!(host);
        late["with"] = json!([VILLAGERS[1]]);
        tries.push(late);
    }
    let mut answer = json!({"tries": tries, "plans": plans});
    if step.ends_with("/wake") {
        let posts = input["posts"].as_array().unwrap();
        let comments: Vec<_> = posts
            .iter()
            .filter(|post| post["author"] == "visitor")
            .map(|post| json!({"post": post["seq"], "text": format!("{agent} was there.")}))
            .collect();
        answer["comments"] = json!(comments);
        answer["reworded"] = json!([]);
    }
    answer
}

/// What two agree on speaks of the day they talk. Whoever wakes first on its own day words it
/// anew and leaves it at that.
fn lean(input: &Value, answer: &mut Value, added: &str) {
    if answer["offer"]["next"].is_object() {
        answer["offer"]["next"]["what"] = json!("Lays out the chart of today.");
    }
    let Some(asked) = input["reword"].as_array() else {
        return;
    };
    let plans = answer["plans"].as_array_mut().unwrap();
    plans.retain(|change| asked.iter().all(|item| item["plan"] != change["plan"]));
    let what = format!("Lays out the chart of yesterday.{added}");
    let what = what.replace("{agent}", input["agent"].as_str().unwrap());
    answer["reworded"] = asked
        .iter()
        .map(|item| json!({"plan": item["plan"], "what": what}))
        .collect();
}

/// A model that does as it is told makes only the moves the input lists.
fn allowed(moves: &Value, change: &Value) -> bool {
    let kind = change["move"].as_str().unwrap();
    kind == "new" || moves[kind].as_array().unwrap().contains(&change["plan"])
}

/// Plays `act`, keeps every request and can be told to talk nonsense.
#[derive(Default)]
pub struct Players {
    sent: Mutex<Vec<Wire>>,
    nonsense: bool,
    /// Dates speak of "today", and this is added when one is put into the words of its day.
    reword: Option<&'static str>,
    cancels: Option<Cancel>,
}

impl Model for Players {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        render(request)
    }
    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        self.sent.lock().unwrap().push(wire.clone());
        if let Some(cancel) = &self.cancels {
            cancel.cancel();
        }
        let answer = if self.nonsense {
            json!({"weather": "fine"})
        } else {
            let mut answer = act(&input(wire));
            if let Some(added) = self.reword {
                lean(&input(wire), &mut answer, added);
            }
            if let Some(plans) = answer.get_mut("plans").and_then(Value::as_array_mut) {
                let moves = &input(wire)["plan_moves"];
                plans.retain(|change| allowed(moves, change));
            }
            answer
        };
        Box::pin(async move { Ok(Box::new(Reply::new(&answer)) as Box<dyn Answering>) })
    }
}

struct Letters(Vec<Outside>);

impl News for Letters {
    fn items<'a>(&'a self, now: At) -> BoxFuture<'a, Result<Vec<Outside>, WorkerError>> {
        let due = move |item: &&Outside| match item {
            Outside::Words { at, .. } => *at <= now.0,
            Outside::Talked { until, .. } => *until <= now.0,
        };
        Box::pin(async move { Ok(self.0.iter().filter(due).cloned().collect()) })
    }
}

/// Keeps how everyone spoke to the others, as Lachesis would.
#[derive(Default)]
struct Keeper(Mutex<BTreeMap<AgentId, Voice>>);

impl Voices for Keeper {
    fn read<'a>(&'a self, scene: &'a Scene) -> BoxFuture<'a, Result<Vec<Voice>, WorkerError>> {
        let known = self.0.lock().unwrap();
        let read = scene.agents.iter().filter_map(|id| known.get(id).cloned());
        let read = read.collect();
        Box::pin(async move { Ok(read) })
    }

    fn ended<'a>(&'a self, ended: &'a Ended) -> BoxFuture<'a, Result<(), WorkerError>> {
        let mut known = self.0.lock().unwrap();
        for one in &ended.spoke {
            let voice = known.entry(one.from.clone()).or_default();
            voice.agent.clone_from(&one.from);
            voice.toward.entry(one.toward.clone()).or_default().spoke = Some(one.how.clone());
        }
        Box::pin(async { Ok(()) })
    }
}

pub struct Town {
    home: PathBuf,
    pub host: PrivateHost,
    letters: Arc<Letters>,
    voices: Arc<Keeper>,
}

impl Town {
    pub async fn open(home: &Path, model: Arc<dyn Model>, letters: Vec<Outside>) -> Self {
        let town = Self {
            home: home.into(),
            host: PrivateHost::new(model, 4096),
            letters: Arc::new(Letters(letters)),
            voices: Arc::default(),
        };
        town.seat().start("world").await.unwrap();
        town
    }

    pub fn seat(&self) -> Arc<FileSeat> {
        Arc::new(FileSeat::open(self.home.join("seat")).unwrap())
    }

    pub fn worker(&self, seat: Arc<FileSeat>) -> Living {
        Living::new(setting(), seat)
            .unwrap()
            .with_news(self.letters.clone())
            .with_voices(self.voices.clone())
    }

    async fn work(
        &self,
        living: &Living,
        seat: Arc<FileSeat>,
        now: u64,
        cancel: &Cancel,
    ) -> Outcome {
        Driver {
            seat,
            host: Runner::Private(&self.host),
            owner: &owner(),
            hold_ms: 1000,
            max_tries: 3,
        }
        .work(living, At(now), cancel)
        .await
        .outcome
    }

    /// Opens the seat and builds the worker again, as a restarted process would.
    pub async fn wake(&self, now: u64) -> Outcome {
        let seat = self.seat();
        self.work(&self.worker(seat.clone()), seat, now, &Cancel::default())
            .await
    }

    async fn settle(&self, now: u64) -> usize {
        let mut steps = 0;
        loop {
            match self.wake(now).await {
                Outcome::Committed(Committed::Written(_)) => steps += 1,
                Outcome::Quiet => return steps,
                other => panic!("step {steps} at {now}: {other:?}"),
            }
        }
    }

    /// Follows the moments the worker itself asks for, up to and including `until`.
    pub async fn live(&self, from: u64, until: u64) {
        let mut now = from;
        loop {
            self.settle(now).await;
            let living = self.worker(self.seat());
            match living.wake_at(&owner(), At(now)).await.unwrap() {
                Some(At(next)) if next <= until => {
                    assert!(next > now, "asked to wake at {next}, not after {now}");
                    now = next;
                }
                _ => return,
            }
        }
    }

    /// Like `live`, but in one process that never restarts.
    async fn stay(&self, living: &Living, from: u64, until: u64) {
        let (mut now, cancel) = (from, Cancel::default());
        loop {
            match self.work(living, self.seat(), now, &cancel).await {
                Outcome::Committed(Committed::Written(_)) => continue,
                Outcome::Quiet => {}
                other => panic!("at {now}: {other:?}"),
            }
            match living.wake_at(&owner(), At(now)).await.unwrap() {
                Some(At(next)) if next <= until => {
                    assert!(next > now, "asked to wake at {next}, not after {now}");
                    now = next;
                }
                _ => return,
            }
        }
    }

    pub async fn records(&self) -> Vec<Record> {
        self.seat()
            .read("world", &owner(), 0, usize::MAX)
            .await
            .unwrap()
    }

    pub async fn life(&self) -> Life {
        self.worker(self.seat()).life().await.unwrap()
    }
}

fn bodies(records: &[Record]) -> Vec<Value> {
    records
        .iter()
        .map(|r| serde_json::from_str(&r.proposal.body.0).unwrap())
        .collect()
}

fn count(records: &[Record], kind: &str) -> usize {
    records.iter().filter(|r| r.proposal.kind == kind).count()
}

/// Judged from the recorded bodies, without the code that wrote them.
fn sound(records: &[Record], life: &Life) {
    let keys: BTreeSet<_> = records.iter().map(|r| &r.key.0).collect();
    assert_eq!(keys.len(), records.len(), "a step happened twice");
    let mut visits: BTreeMap<String, Vec<(u64, u64, String)>> = BTreeMap::new();
    let mut opened = BTreeMap::new();
    let mut talking: BTreeMap<String, u64> = BTreeMap::new();
    let mut agreed: BTreeMap<String, u64> = BTreeMap::new();
    for (record, body) in records.iter().zip(bodies(records)) {
        if record.proposal.kind == "life_wake" {
            let (who, at) = (
                body["agent"].as_str().unwrap(),
                body["at"].as_u64().unwrap(),
            );
            // Everyone wakes up at home, wherever the last day ended.
            let home = (at, at, format!("{who}-home"));
            visits.entry(who.into()).or_default().push(home);
        }
        if record.proposal.kind == "life_rethink" {
            // On second thought they may leave what they were doing.
            let past = visits.get_mut(body["agent"].as_str().unwrap()).unwrap();
            let last = past.last_mut().unwrap();
            last.1 = last.1.min(body["at"].as_u64().unwrap()).max(last.0);
        }
        for (n, offer) in body["agreed"].as_array().into_iter().flatten().enumerate() {
            let new = || format!("{}#{n}", record.key.0);
            let id = offer["plan"].as_str().map_or_else(new, str::to_owned);
            if let Some(at) = offer["next"]["at"].as_u64() {
                agreed.insert(id, at);
            }
        }
        for change in body["plans"].as_array().into_iter().flatten() {
            let (who, at) = (
                body["agent"].as_str().unwrap(),
                body["at"].as_u64().unwrap(),
            );
            if change["move"] == "new" {
                let (_, _, here) = visits[who].last().unwrap();
                let free = at.max(talking.get(who).copied().unwrap_or(0));
                let way = if change["next"]["place"] == json!(here) {
                    0
                } else {
                    WAY
                };
                let next = change["next"]["at"].as_u64();
                assert!(
                    next.is_none_or(|next| free + way <= next),
                    "{who} set out before deciding to: {body}"
                );
            } else if change["move"] == "worded" {
                // Other words for a date leave its hour as the two agreed on it.
                let step = change["plan"].as_str().and_then(|id| agreed.get(id));
                assert!(
                    step.is_none_or(|step| change["step"]["at"] == *step),
                    "new words for what is not agreed on: {body}"
                );
            } else if change["move"] != "drop" {
                let step = change["plan"].as_str().and_then(|id| agreed.get(id));
                assert!(
                    step.is_none_or(|step| *step < at),
                    "{who} alone changed what two agreed on: {body}"
                );
            }
        }
        if record.proposal.kind == "life_sleep" {
            let (who, at) = (
                body["agent"].as_str().unwrap(),
                body["at"].as_u64().unwrap(),
            );
            assert!(
                talking.get(who).is_none_or(|until| *until <= at),
                "{who} fell asleep while talking: {body}"
            );
        }
        for v in body["verdicts"].as_array().into_iter().flatten() {
            // Its time has come, so nothing is left to change.
            if let Some(plan) = v["attempt"]["plan"].as_str() {
                agreed.remove(plan);
            }
            if v["result"] != "went" {
                continue;
            }
            let (from, until) = (&v["attempt"]["at"], &v["attempt"]["until"]);
            let visit = (
                from.as_u64().unwrap(),
                until.as_u64().unwrap(),
                v["attempt"]["place"].as_str().unwrap().to_owned(),
            );
            let past = visits
                .entry(v["agent"].as_str().unwrap().into())
                .or_default();
            if let Some(last) = past.last() {
                // Only a promise ends an activity early, and nothing ends a talk early.
                let who = v["agent"].as_str().unwrap();
                let done = if v["attempt"]["plan"].is_null() {
                    last.1
                } else {
                    last.0
                };
                let free = done.max(talking.get(who).copied().unwrap_or(0));
                let way = if last.2 == visit.2 { 0 } else { WAY };
                assert!(
                    free + way <= visit.0,
                    "{who} got there too fast: {last:?}, free at {free}, {visit:?}"
                );
                assert!(
                    last.1 <= visit.0,
                    "{} is in two places: {last:?}, {visit:?}",
                    v["agent"]
                );
            }
            past.push(visit);
        }
        if record.proposal.kind == "life_open" {
            opened.insert(body["meeting"].to_string(), body["encounter"].clone());
        }
        if let Some(until) = body["until"]
            .as_u64()
            .filter(|_| body["meeting"].is_string())
        {
            let encounter = opened
                .get(&body["meeting"].to_string())
                .unwrap_or(&body["encounter"]);
            for who in encounter["agents"].as_array().unwrap() {
                let before = talking.insert(who.as_str().unwrap().into(), until);
                assert!(
                    before <= body["at"].as_u64(),
                    "{who} was still talking elsewhere: {body}"
                );
            }
        }
        if matches!(record.proposal.kind.as_str(), "life_open" | "life_chat") {
            let at = body["at"].as_u64().unwrap();
            for who in body["encounter"]["agents"].as_array().unwrap() {
                let (_, _, place) = visits[who.as_str().unwrap()].last().unwrap();
                assert_eq!(
                    body["encounter"]["place"],
                    json!(place),
                    "{who} met elsewhere at {at}: {body}"
                );
            }
        }
    }
    let absent: BTreeMap<_, _> = records
        .iter()
        .zip(bodies(records))
        .flat_map(|(record, body)| {
            let verdicts = body["verdicts"].as_array().cloned().unwrap_or_default();
            verdicts.into_iter().map(move |v| {
                let key = (record.seq, v["agent"].as_str().unwrap().to_owned());
                (key, v["missed"].as_array().cloned().unwrap_or_default())
            })
        })
        .collect();
    for (agent, items) in &life.known {
        for known in items {
            // Whoever was not found there was not there in any memory of it.
            if let Some(missed) = absent.get(&(known.event, agent.clone())) {
                for who in &known.with {
                    assert!(
                        !missed.contains(&json!(who)),
                        "{agent} remembers {who}, who never came: {known:?}"
                    );
                }
            }
            assert!(known.learned >= known.occurred, "{agent} knew too early");
            assert!(known.event <= known.seq, "{agent} knew before the record");
        }
    }
    for (record, body) in records.iter().zip(bodies(records)) {
        assert!(body.get("shifts").is_none());
        for side in body["sides"].as_array().into_iter().flatten() {
            assert!(side.get("felt").is_none() && side.get("shifts").is_none());
        }
        if !matches!(record.proposal.kind.as_str(), "life_chat" | "life_close")
            || !body["what"].is_string()
        {
            continue;
        }
        let meeting = opened
            .get(&body["meeting"].to_string())
            .unwrap_or(&body["encounter"]);
        for id in VILLAGERS {
            let actual = life.meetings(id).find(|item| item.seq == record.seq);
            if meeting["agents"].as_array().unwrap().contains(&json!(id)) {
                let event = actual.expect("a participant knows the shared account");
                assert_eq!(event.what, body["what"]);
                assert_eq!(event.event, record.seq);
                assert_eq!(event.with.len(), 1);
                assert_ne!(event.with[0], id);
                assert!(
                    meeting["agents"]
                        .as_array()
                        .unwrap()
                        .contains(&json!(event.with[0]))
                );
            } else {
                assert!(actual.is_none(), "a bystander received a private meeting");
            }
        }
    }
}

/// A private text reaches no request but its owner's. How one spoke to another was heard by
/// both, so it may also reach the one request that tells a passing exchange of these two.
fn private(sent: &[Wire]) {
    let mut own = 0;
    for wire in sent {
        let input = input(wire);
        let mind = input["agent"].as_str().or(input["you"].as_str());
        let bytes = String::from_utf8_lossy(&wire.bytes);
        let sheets = input["sheets"].as_array();
        let pair: Vec<_> = sheets.into_iter().flatten().map(|s| &s["id"]).collect();
        for id in VILLAGERS {
            if bytes.contains(&format!("secret-{id}-")) {
                assert_eq!(mind, Some(id), "a secret of {id} leaked");
                own += 1;
            }
            for other in VILLAGERS {
                if bytes.contains(&format!("between-{id}-{other}-")) {
                    let named = |i: usize| input["people"][i]["name"].is_string();
                    let theirs = pair.len() == 2
                        && named(0)
                        && named(1)
                        && [id, other].iter().all(|a| pair.contains(&&json!(a)));
                    assert!(
                        mind == Some(id) || theirs,
                        "how {id} spoke to {other} leaked"
                    );
                }
            }
        }
    }
    assert!(own > 0, "no request carried a secret to check");
}

#[tokio::test]
async fn days_follow_each_other_in_one_sound_world() {
    let home = tempfile::tempdir().unwrap();
    let model = Arc::new(Players::default());
    let town = Town::open(home.path(), model.clone(), vec![]).await;
    town.live(START, START + 4 * DAY).await;
    let records = town.records().await;
    let life = town.life().await;
    sound(&records, &life);
    private(&model.sent.lock().unwrap());
    let again = |wire: &Wire| {
        let input = input(wire);
        input["turn"].is_u64() && input["toward"]["spoke"].is_string()
    };
    assert!(
        model.sent.lock().unwrap().iter().any(again),
        "nobody was told how they last spoke to the other"
    );
    assert!(records.iter().all(|r| r.proposal.kind.starts_with("life_")));
    assert_eq!(count(&records, "life_wake"), 16);
    assert_eq!(count(&records, "life_sleep"), 16);
    for kind in [
        "life_tick",
        "life_chat",
        "life_open",
        "life_turn",
        "life_close",
    ] {
        assert!(count(&records, kind) > 0, "no {kind}");
    }
    // An agreement made on one day is kept on the next and ended after that.
    let done: Vec<_> = life
        .plans
        .values()
        .filter(|p| p.state == PlanState::Done && p.agents.len() == 2)
        .collect();
    assert!(!done.is_empty());
    for plan in done {
        assert!(!plan.kept.is_empty() && plan.trail.len() >= 3);
    }
    // What came between two of them at one meeting ended at a later one, and
    // never at night, when they answered that it was not over.
    let ended: Vec<_> = life.matters.values().filter_map(|m| m.settled).collect();
    assert!(!ended.is_empty());
    for record in records.iter().filter(|r| ended.contains(&r.seq)) {
        assert_eq!(record.proposal.kind, "life_close");
    }
    let missed = |b: &Value| b["verdicts"].to_string().contains(r#""missed":[""#);
    assert!(bodies(&records).iter().any(missed), "nobody was missed");
    let hurried = |b: &Value| {
        let mut went = b["verdicts"].as_array().into_iter().flatten();
        went.any(|v| v["attempt"]["at"].as_u64().unwrap() % DAY == 8 * HOUR + WAY)
    };
    assert!(bodies(&records).iter().any(hurried), "nobody hurried");
    let undated = |b: &Value| {
        let mut plans = b["plans"].as_array().into_iter().flatten();
        plans.any(|p| p["move"] == "new" && p["next"].is_null())
    };
    assert!(
        bodies(&records).iter().any(undated),
        "nobody decided too late"
    );
    let bedtime = |b: &Value| {
        let until = b["until"].as_u64().filter(|_| b["meeting"].is_string());
        until.is_some_and(|until| (until - START) % DAY == 22 * HOUR + 60_000)
    };
    assert!(bodies(&records).iter().any(bedtime), "nobody talked late");
    let passing = |w: &Wire| {
        let sheets = &input(w)["sheets"];
        sheets.is_array() && sheets.to_string().contains("between-")
    };
    assert!(
        model.sent.lock().unwrap().iter().any(passing),
        "nobody was shown how they had spoken to whom they passed"
    );
    let living = town.worker(town.seat());
    let mut told = 0;
    for id in VILLAGERS {
        for note in [
            living.tell(&life, At(life.now), id, &[]),
            living.today(&life, At(life.now), id),
        ] {
            let Some(note) = note else { continue };
            assert!(
                !note.text.contains("between-") && !note.text.contains("secret-"),
                "{}",
                note.text
            );
            told += 1;
        }
    }
    assert!(told > 0, "nobody had anything to tell");
    let meeting = life.meetings("kite").next().unwrap();
    assert!(
        living
            .why(&life, "kite", &meeting.with[0])
            .contains(&meeting.seq)
    );
}

/// Here the kit acts as the host. It gives Moirai one participant's shared
/// observation, then stops World before asking what that event might mean.
#[tokio::test]
async fn a_meeting_can_be_interpreted_privately_while_world_is_off() {
    use psys_cognition::mind::{
        claim::{Claim, Kind, Moment, Quote, Ref, Span, Visibility},
        engine::{NAME, kind},
        ports::Kept,
        reading::Reading,
        thought::{Material, Thought},
    };
    use psys_outlets::{
        Json, Owner,
        commit::{Claimed, Proposal, Step, StepKey},
    };

    async fn keep(seat: &FileSeat, who: &Owner, key: String, seen: u64, claim: &Claim) -> u64 {
        let at = At(claim.learned_at.0.try_into().unwrap());
        let step = Step {
            engine: NAME.into(),
            owner: who.clone(),
            key: StepKey(key),
            basis: claim.rests_on(),
            seen: Some(seen),
        };
        let Claimed::Yours(ticket) = seat.claim(step, at, 1000, 1).await.unwrap() else {
            panic!("Moirai should still be running")
        };
        let proposal = Proposal {
            kind: kind::CLAIM.into(),
            at,
            made_from: claim.rests_on(),
            body: Json(serde_json::to_string(claim).unwrap()),
        };
        let Committed::Written(ids) = seat.commit(ticket, vec![proposal]).await.unwrap() else {
            panic!("expected one memory")
        };
        let [id] = <[_; 1]>::try_from(ids).unwrap();
        id
    }

    let home = tempfile::tempdir().unwrap();
    let town = Town::open(home.path(), Arc::new(Players::default()), vec![]).await;
    town.live(START, START + DAY).await;
    let records = town.records().await;
    let life = town.life().await;
    let event = life
        .meetings("kite")
        .find(|k| k.what == "They compared two charts.")
        .unwrap();
    let other = &event.with[0];
    let who = |agent| Owner::new(owner().product(), owner().person(), agent).unwrap();
    let kite = who("kite");
    let seat = town.seat();
    seat.start(NAME).await.unwrap();
    let source = records.iter().find(|row| row.seq == event.seq).unwrap();
    let offset = source.proposal.body.0.find(&event.what).unwrap();
    let observation = Claim {
        holder: "kite".into(),
        kind: Kind::Event,
        confidence: None,
        visibility: Visibility::Private,
        layer: Default::default(),
        revision_state: None,
        text: event.what.clone(),
        about: event.with.clone(),
        fiction: true,
        always: false,
        said_at: Some(Moment(event.occurred.try_into().unwrap())),
        learned_at: Moment(event.learned.try_into().unwrap()),
        held: Span::default(),
        utc_offset_min: Some(0),
        held_utc_offset_min: None,
        origin: None,
        relation: None,
        replaces: None,
        derived_from: vec![],
        evidence: vec![Quote {
            line: Ref {
                id: format!("record:{}", event.seq),
                revision: 1,
            },
            start: offset.try_into().unwrap(),
            end: (offset + event.what.len()).try_into().unwrap(),
        }],
    };
    let seq = keep(
        &seat,
        &kite,
        format!("meeting/1/{}", event.seq),
        0,
        &observation,
    )
    .await;
    seat.stop("world").await.unwrap();
    let material = Material {
        holder: "kite".into(),
        fresh: vec![Kept {
            seq,
            claim: observation,
            replaced_by: None,
            undecided: vec![],
            repeats: vec![],
        }],
        ..Material::default()
    };
    let now = Moment((START + DAY).try_into().unwrap());
    let [question] = <[_; 1]>::try_from(Reading.ask(&material, now)).unwrap();
    assert!(!question.input.contains("secret-"));
    let answer = Json(
        json!({"readings":[{
            "about":[other], "guess":format!("{other} may enjoy working together."),
            "because":"They took time to compare their charts.", "sources":[seq], "replaces":null
        }]})
        .to_string(),
    );
    let offer = Reading.read(&material, &question, &answer, now).unwrap();
    let [reading] = <[_; 1]>::try_from(offer.claims).unwrap();
    assert_eq!(reading.kind, Kind::Reading);
    assert_eq!(reading.holder, "kite");
    assert!(reading.fiction && !reading.always);
    assert!(reading.visible_to("kite") && !reading.visible_to(other));
    assert_eq!(
        reading.rests_on(),
        [SourceRef {
            id: format!("record:{seq}"),
            revision: 1
        }]
    );
    keep(&seat, &kite, question.key, seq, &reading).await;
    let stored = town.seat().read(NAME, &kite, 0, 3).await.unwrap();
    assert_eq!(stored.len(), 2);
    assert_eq!(
        serde_json::from_str::<Claim>(&stored[1].proposal.body.0).unwrap(),
        reading
    );
    assert!(seat.read(NAME, &who(other), 0, 3).await.unwrap().is_empty());
    seat.start("world").await.unwrap();
    assert_eq!(town.seat().read(NAME, &kite, 0, 3).await.unwrap(), stored);
    assert_eq!(town.records().await, records);
    assert_eq!(town.life().await, life);
}

#[tokio::test]
async fn new_words_for_a_date_bring_the_other_nothing_but_the_day() {
    for (added, taken) in [("", true), (" secret-{agent}-worded", false)] {
        let home = tempfile::tempdir().unwrap();
        let model = Arc::new(Players {
            reword: Some(added),
            ..Players::default()
        });
        let town = Town::open(home.path(), model.clone(), vec![]).await;
        town.live(START, START + 2 * DAY).await;
        let sent = model.sent.lock().unwrap().clone();
        private(&sent);
        assert!(
            sent.iter().any(|w| input(w)["reword"].is_array()),
            "no date was worded before its day"
        );
        // Someone who was not asked for new words reads those of the other.
        let read = sent.iter().map(input).any(|i| {
            i["reword"].is_null() && i["plans"].to_string().contains("chart of yesterday")
        });
        assert_eq!(read, taken);
        let (records, life) = (town.records().await, town.life().await);
        sound(&records, &life);
        let worded = |b: &Value| b["plans"].to_string().contains(r#""move":"worded""#);
        assert_eq!(bodies(&records).iter().any(worded), taken);
        let living = town.worker(town.seat());
        for id in VILLAGERS {
            for note in [
                living.tell(&life, At(life.now), id, &[]),
                living.today(&life, At(life.now), id),
            ] {
                assert!(note.is_none_or(|n| !n.text.contains("-worded")));
            }
        }
        for plan in life.plans.values().filter(|p| p.agents.len() == 2) {
            let next = plan.next.as_ref();
            assert!(next.is_none_or(|n| !n.what.contains("-worded")));
        }
    }
}

#[tokio::test]
async fn a_restart_at_every_step_writes_the_same_ledger() {
    let homes = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let until = START + 2 * DAY;
    let restarted = Town::open(homes[0].path(), Arc::new(Players::default()), vec![]).await;
    restarted.live(START, until).await;

    let steady = Town::open(homes[1].path(), Arc::new(Players::default()), vec![]).await;
    let seat = steady.seat();
    let living = steady.worker(seat.clone());
    let cancel = Cancel::default();
    let mut now = START;
    loop {
        match steady.work(&living, seat.clone(), now, &cancel).await {
            Outcome::Committed(Committed::Written(_)) => {}
            Outcome::Quiet => match living.wake_at(&owner(), At(now)).await.unwrap() {
                Some(At(next)) if next <= until => now = next,
                _ => break,
            },
            other => panic!("{other:?}"),
        }
    }
    let expected = steady.records().await;
    assert!(count(&expected, "life_close") > 0);
    assert_eq!(restarted.records().await, expected);
    let before = living.life().await.unwrap();
    assert_eq!(restarted.life().await, before);

    // The running worker also lets go of a record that is withdrawn itself.
    let last = expected.last().unwrap().seq;
    seat.withdraw(&format!("record:{last}")).unwrap();
    let after = living.life().await.unwrap();
    assert_ne!(after, before);
    assert_eq!(after, steady.life().await);
}

#[tokio::test]
async fn a_long_absence_closes_once_and_invents_nothing() {
    let mut costs = Vec::new();
    for days in [7, 28] {
        let home = tempfile::tempdir().unwrap();
        let model = Arc::new(Players::default());
        let town = Town::open(home.path(), model.clone(), vec![]).await;
        // Stops after the first meetings, with agreements for the next day.
        let left = START + 19 * HOUR;
        town.live(START, left).await;
        let before = town.records().await;
        let promised = town.life().await.plans;
        assert!(promised.values().any(|p| p.next.is_some()));

        let back = START + days * DAY + 12 * HOUR;
        let asked = model.sent.lock().unwrap().len();
        let steps = town.settle(back).await;
        costs.push((steps, model.sent.lock().unwrap().len() - asked));
        let records = town.records().await;
        assert_eq!(records[..before.len()], before);
        assert_eq!(count(&records, "life_gap"), 1);
        assert!(
            records[before.len()..]
                .iter()
                .all(|r| r.proposal.at.0 >= back),
            "something was made up for the absence"
        );
        let life = town.life().await;
        for id in promised.keys() {
            assert_ne!(life.plans[id].state, PlanState::Failed, "{id}");
        }
        town.live(back, back + DAY).await;
        sound(&town.records().await, &town.life().await);
    }
    assert_eq!(costs[0], costs[1], "a longer absence cost more");
}

#[tokio::test]
async fn work_in_front_goes_first_and_a_cancelled_step_comes_back_whole() {
    let home = tempfile::tempdir().unwrap();
    let model = Arc::new(Players::default());
    let town = Town::open(home.path(), model.clone(), vec![]).await;
    let now = START + 8 * HOUR;
    let person = town.host.person();
    assert_eq!(town.wake(now).await, Outcome::Yielded);
    assert!(model.sent.lock().unwrap().is_empty());
    assert!(town.records().await.is_empty());
    drop(person);

    let cancel = Cancel::default();
    let cut = Arc::new(Players {
        cancels: Some(cancel.clone()),
        ..Players::default()
    });
    let hurried = Town::open(home.path(), cut.clone(), vec![]).await;
    let seat = hurried.seat();
    let end = hurried
        .work(&hurried.worker(seat.clone()), seat, now, &cancel)
        .await;
    assert_eq!(end, Outcome::Cancelled);
    assert!(town.records().await.is_empty());

    assert_eq!(
        town.wake(now).await,
        Outcome::Committed(Committed::Written(vec![1]))
    );
    let (cut, whole) = (cut.sent.lock().unwrap(), model.sent.lock().unwrap());
    assert_eq!(cut[0].bytes, whole[0].bytes);
}

#[tokio::test]
async fn unusable_answers_invent_nothing_and_stop_the_world_until_it_is_resumed() {
    let home = tempfile::tempdir().unwrap();
    let nonsense = Arc::new(Players {
        nonsense: true,
        ..Players::default()
    });
    let town = Town::open(home.path(), nonsense, vec![]).await;
    let mut now = START + 8 * HOUR;
    let halted = loop {
        match town.wake(now).await {
            Outcome::Committed(Committed::Written(_)) | Outcome::Unreadable => {}
            Outcome::Held(At(until)) => now = until,
            Outcome::Halted(steps) => break steps,
            other => panic!("{other:?}"),
        }
    };
    let before = town.records().await;
    assert_eq!(
        before.iter().map(|r| r.key.clone()).collect::<Vec<_>>(),
        halted
    );
    for body in bodies(&before) {
        assert_eq!(body["gave_up"], true);
        assert_eq!([&body["tries"], &body["plans"]], [&json!([]), &json!([])]);
    }

    let town = Town::open(home.path(), Arc::new(Players::default()), vec![]).await;
    assert_eq!(town.wake(now).await, Outcome::Halted(halted));
    town.seat().resume("world", &owner()).await.unwrap();
    town.live(now, START + 2 * DAY).await;
    let records = town.records().await;
    assert_eq!(records[..before.len()], before);
    assert!(count(&records, "life_open") > 0);
    sound(&records, &town.life().await);
}

#[tokio::test]
async fn a_letter_changes_the_day_and_leaves_with_its_source() {
    let home = tempfile::tempdir().unwrap();
    let model = Arc::new(Players::default());
    let letter = Outside::Words {
        source: SourceRef {
            id: "letter".into(),
            revision: 1,
        },
        author: "visitor".into(),
        to: vec!["kite".into()],
        text: "secret-kite-letter: the ferry is late.".into(),
        at: START + 10 * HOUR,
    };
    let town = Town::open(home.path(), model.clone(), vec![letter]).await;
    town.live(START, START + 9 * HOUR).await;
    // Only the product knows when a letter comes, so it wakes the worker.
    town.settle(START + 10 * HOUR).await;
    let records = town.records().await;
    assert_eq!(count(&records, "life_in"), 1);
    assert_eq!(count(&records, "life_rethink"), 1);
    assert_eq!(bodies(&records).last().unwrap()["agent"], "kite");
    private(&model.sent.lock().unwrap());
    let told = |life: &Life| {
        life.known
            .get("kite")
            .into_iter()
            .flatten()
            .any(|k| matches!(k.how, How::Told { .. }))
    };
    assert!(told(&town.life().await));

    town.seat().withdraw("letter").unwrap();
    assert!(!told(&town.life().await));
    let asked = model.sent.lock().unwrap().len();
    // A product may still list the letter for a while. The world goes on without it.
    town.live(START + 12 * HOUR, START + 2 * DAY).await;
    sound(&town.records().await, &town.life().await);
    let sent = model.sent.lock().unwrap();
    assert!(sent.len() > asked);
    for wire in &sent[asked..] {
        assert!(!String::from_utf8_lossy(&wire.bytes).contains("the ferry is late"));
    }
}

#[tokio::test]
async fn the_person_posts_and_everyone_answers_once_until_it_is_taken_back() {
    let home = tempfile::tempdir().unwrap();
    let model = Arc::new(Players::default());
    let post = Outside::Words {
        source: SourceRef {
            id: "post".into(),
            revision: 1,
        },
        author: "visitor".into(),
        to: vec![],
        text: "The lighthouse is lit again.".into(),
        at: START + 10 * HOUR,
    };
    let town = Town::open(home.path(), model.clone(), vec![post]).await;
    town.live(START, START + 9 * HOUR).await;
    town.settle(START + 10 * HOUR).await;
    let posted = |life: &Life| {
        life.posts
            .values()
            .find(|p| p.author == "visitor")
            .map(|p| (p.text.clone(), p.comments.clone()))
    };
    let (text, comments) = posted(&town.life().await).unwrap();
    assert_eq!(text, "The lighthouse is lit again.");
    assert!(comments.is_empty(), "nobody has woken to read it yet");

    town.live(START + 10 * HOUR, START + 3 * DAY).await;
    let (_, comments) = posted(&town.life().await).unwrap();
    let mut readers: Vec<_> = comments.iter().map(|(who, ..)| who.as_str()).collect();
    readers.sort_unstable();
    let mut everyone = VILLAGERS;
    everyone.sort_unstable();
    assert_eq!(readers, everyone);
    for (who, at, said) in &comments {
        assert_eq!(said, &format!("{who} was there."));
        assert!((START + DAY..START + 2 * DAY).contains(at));
    }
    let shown = model.sent.lock().unwrap().iter().map(input).fold(
        BTreeMap::<String, usize>::new(),
        |mut shown, input| {
            let posts = input["posts"].as_array().into_iter().flatten();
            for _ in posts.filter(|p| p["author"] == "visitor") {
                *shown.entry(input["agent"].to_string()).or_default() += 1;
            }
            shown
        },
    );
    assert_eq!(shown.len(), VILLAGERS.len());
    assert!(shown.values().all(|n| *n == 1), "shown again: {shown:?}");
    sound(&town.records().await, &town.life().await);

    let running = town.worker(town.seat());
    town.stay(&running, START + 3 * DAY, START + 3 * DAY).await;
    town.seat().withdraw("post").unwrap();
    assert_eq!(posted(&town.life().await), None);
    let asked = model.sent.lock().unwrap().len();
    // The worker that read the post before it was taken back goes on.
    town.stay(&running, START + 3 * DAY, START + 4 * DAY).await;
    town.live(START + 4 * DAY, START + 5 * DAY).await;
    sound(&town.records().await, &town.life().await);
    let sent = model.sent.lock().unwrap();
    assert!(sent.len() > asked);
    for wire in &sent[asked..] {
        assert!(!String::from_utf8_lossy(&wire.bytes).contains("The lighthouse is lit again."));
    }
}

/// Takes back a line once, while a model is asked `during` and has read it.
struct TakesBack {
    players: Players,
    seat: PathBuf,
    during: fn(&Value) -> bool,
    line: fn(&Value) -> bool,
    gone: Mutex<Option<u64>>,
}

impl Model for TakesBack {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        self.players.wire(request)
    }
    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        let input = input(wire);
        let due = (self.during)(&input);
        Box::pin(async move {
            if due && self.gone.lock().unwrap().is_none() {
                let seat = FileSeat::open(&self.seat).unwrap();
                let records = seat.read("world", &owner(), 0, usize::MAX).await.unwrap();
                let mut said = records.iter().zip(bodies(&records)).rev();
                let taken = said.find(|(_, b)| (self.line)(b)).unwrap().0.seq;
                seat.withdraw(&format!("record:{taken}")).unwrap();
                *self.gone.lock().unwrap() = Some(taken);
            }
            self.players.send(wire, cancel).await
        })
    }
}

/// The first day up to the step that read the line, which must not be written.
async fn take_back(
    home: &Path,
    during: fn(&Value) -> bool,
    line: fn(&Value) -> bool,
) -> (Town, u64, Vec<Record>) {
    let model = Arc::new(TakesBack {
        players: Players::default(),
        seat: home.join("seat"),
        during,
        line,
        gone: Mutex::default(),
    });
    let town = Town::open(home, model.clone(), vec![]).await;
    let mut now = START;
    loop {
        let before = town.records().await;
        let outcome = town.wake(now).await;
        let gone = *model.gone.lock().unwrap();
        if let Some(gone) = gone {
            assert!(
                !matches!(outcome, Outcome::Committed(Committed::Written(_))),
                "a step that read a line taken back was written: {outcome:?}"
            );
            let left: Vec<_> = before.into_iter().filter(|r| r.seq != gone).collect();
            assert_eq!(town.records().await, left);
            return (town, now, left);
        }
        match outcome {
            Outcome::Committed(Committed::Written(_)) => {}
            Outcome::Quiet => {
                let living = town.worker(town.seat());
                let At(next) = living.wake_at(&owner(), At(now)).await.unwrap().unwrap();
                assert!(next > now && next < START + DAY, "nobody talked");
                now = next;
            }
            other => panic!("at {now}: {other:?}"),
        }
    }
}

#[tokio::test]
async fn a_line_taken_back_while_the_talk_is_closed_leaves_no_agreement() {
    let home = tempfile::tempdir().unwrap();
    let closing = |input: &Value| input["you"].is_string() && input["turn"].is_null();
    let accepted = |body: &Value| body["words"]["answer"]["yes"] == true;
    let (town, now, _) = take_back(home.path(), closing, accepted).await;
    town.settle(now).await;
    let records = town.records().await;
    let mut closes = bodies(&records)
        .into_iter()
        .filter(|b| b["kind"] == "close");
    let close = closes.next().expect("the talk never ended");
    assert_eq!(close["agreed"], json!([]));
    sound(&records, &town.life().await);
}

#[tokio::test]
async fn a_line_taken_back_while_it_is_answered_gets_no_answer() {
    let home = tempfile::tempdir().unwrap();
    let answering = |input: &Value| input["turn"] == 2;
    let line = |body: &Value| body["kind"] == "turn";
    let (town, mut now, left) = take_back(home.path(), answering, line).await;
    assert_eq!(count(&left, "life_turn"), 0);
    // The refused step is asked again once its lease has run out.
    loop {
        match town.wake(now).await {
            Outcome::Committed(Committed::Written(_)) => {}
            Outcome::Held(At(until)) if until > now => now = until,
            Outcome::Quiet => break,
            other => panic!("at {now}: {other:?}"),
        }
    }
    let records = town.records().await;
    assert!(count(&records, "life_close") > 0, "the talk never ended");
    sound(&records, &town.life().await);
}
