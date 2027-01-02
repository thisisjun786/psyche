// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::{
    draw::tests::support::{
        self, Told,
        seat::{Place, Seat},
    },
    life::{Living, ledger, support as life},
    voices::{Ended, Scene, Voice, Voices},
};
use psys_outlets::{
    Json,
    commit::{Claimed, Commit, Committed, RecordReader, StepKey},
    outlets::SourceRef,
    run::CallProfile,
    seat_test::{Bench, block},
};
use serde_json::{Value, json};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};

mod buckets;

const NOON: At = At(12 * support::HOUR);
const FEE: &str = "Cancelling before the 14th costs a fee of 300 euros.";
const TRAFFIC: &str = "The old server handled 40 requests a second last week.";

fn src(id: &str) -> SourceRef {
    SourceRef {
        id: id.into(),
        revision: 1,
    }
}

fn evidence(id: &str, text: &str, to: &[&str]) -> Evidence {
    Evidence {
        files: vec![],
        id: id.into(),
        source: src(&format!("file/{id}")),
        text: text.into(),
        to: to.iter().map(|to| (*to).into()).collect(),
    }
}

fn matter(id: &str) -> Matter {
    Matter {
        cause: None,
        id: id.into(),
        at: NOON,
        by: Some(At(NOON.0 + support::HOUR)),
        question: "Do we leave the old server this month?".into(),
        source: Some(src("ask")),
        evidence: vec![
            evidence("contract", FEE, &["ada"]),
            evidence("load", TRAFFIC, &["ben"]),
        ],
    }
}

fn space(id: &str, reality: Reality, protocol: Protocol) -> Space {
    Space::new(id, reality, protocol).unwrap()
}

fn advisory() -> Space {
    space("advisory", Reality::Real, Protocol::BlindRound)
}

fn room(seat: &Seat, space: Space, matters: Vec<Matter>) -> Room {
    Room::new(
        space,
        support::owner(),
        vec!["ada".into(), "ben".into()],
        Arc::new(seat.clone()),
        CallProfile::new("scripted", "low"),
        Arc::new(matters),
    )
    .unwrap()
}

fn points() -> Value {
    json!([{"claim":"Wait until the 14th.","evidence":["contract"],"quote":"costs a fee of 300 euros"}])
}

/// What a model says to each kind of request.
fn reply(run: &Private) -> Value {
    let me = run.lane.0.rsplit('/').next().unwrap();
    match run.label.as_str() {
        "space_opinion" => {
            json!({"answer":format!("{me}-answer"),"points":points(),"conditions":[],"unknowns":[]})
        }
        "space_advice" => json!({"answer":"Leave on the 15th.","points":points(),
            "conditions":points(),"disputes":[],"unknowns":["The new price."]}),
        "space_turn" => json!({"say":format!("{me}-line"),"evidence":["contract"],"done":false}),
        "space_draft" => json!({"draft":format!("{me}-draft")}),
        "space_critique" => json!({"notes":[{"of":"ada","points":[format!("{me}-note")]},
            {"of":"ben","points":[format!("{me}-note")]}]}),
        "space_revision" => json!({"draft":format!("{me}-again"),"changed":["The end."]}),
        "world_event" | "world_views" => {
            let input: Value = serde_json::from_str(&run.input).unwrap();
            let step = life_step(input["step"].as_str().unwrap());
            serde_json::from_str(&support::answer(&step).0).unwrap()
        }
        other => panic!("unexpected request {other}"),
    }
}

fn life_step(key: &str) -> Step {
    Step {
        engine: "world".into(),
        owner: support::owner(),
        key: StepKey(key.into()),
        basis: vec![],
        seen: None,
    }
}

/// Drives a worker until it is quiet and returns every request it sent.
fn drive(
    seat: &Seat,
    worker: &dyn Worker,
    now: At,
    reply: &dyn Fn(&Private) -> Value,
) -> Vec<Private> {
    let mut sent = vec![];
    while step(seat, worker, now, reply, &mut sent) {}
    sent
}

fn step(
    seat: &Seat,
    worker: &dyn Worker,
    now: At,
    reply: &dyn Fn(&Private) -> Value,
    sent: &mut Vec<Private>,
) -> bool {
    let owner = support::owner();
    let Some(todo) = block(worker.next(&owner, now)).unwrap() else {
        return false;
    };
    let step = support::step(&todo).clone();
    assert_eq!((step.engine.as_str(), &step.owner), (worker.name(), &owner));
    let claim = match block(seat.claim(step.clone(), now, 10, 3)).unwrap() {
        Claimed::Yours(claim) => claim,
        other => panic!("{}: {other:?}", step.key.0),
    };
    let proposals = match todo {
        Todo::Ready(_, proposals) => proposals,
        Todo::Ask(_, runs) => {
            let answers: Vec<_> = runs
                .iter()
                .map(|run| Json(reply(run).to_string()))
                .collect();
            let asked: Vec<_> = runs
                .iter()
                .zip(&answers)
                .map(|(run, answer)| Asked { run, answer })
                .collect();
            sent.extend(runs.iter().cloned());
            worker.read(&step, &asked).unwrap()
        }
    };
    let committed = block(seat.commit(claim, proposals)).unwrap();
    assert!(matches!(committed, Committed::Written(_)), "{committed:?}");
    true
}

fn rows(seat: &Seat, engine: &str) -> Vec<Record> {
    block(seat.read(engine, &support::owner(), 0, 1000)).unwrap()
}

fn kinds(seat: &Seat, engine: &str) -> Vec<String> {
    let rows = rows(seat, engine).into_iter();
    rows.map(|row| row.proposal.kind).collect()
}

fn start(engines: &[&str]) -> Place {
    let place = Place::new();
    for engine in engines {
        block(place.1.start(engine)).unwrap();
    }
    place
}

fn village() -> Space {
    let turns = Protocol::Turns { limit: 20 };
    space(crate::life::VILLAGE, Reality::Fiction, turns)
}

#[test]
fn a_village_that_is_off_changes_nothing_in_the_advisory_room() {
    let run = |village_on: bool| {
        let place = start(&["world", "space/advisory"]);
        let seat = &place.1;
        let matters = vec![matter("move"), {
            let mut later = matter("next");
            later.at = At(NOON.0 + 5);
            later
        }];
        let mut kernel = Kernel::default();
        kernel
            .attach(village(), true, support::owner(), support::world(seat))
            .unwrap();
        let advisory = room(seat, advisory(), matters);
        kernel
            .attach(advisory.space().clone(), true, support::owner(), advisory)
            .unwrap();
        if !village_on {
            kernel.switch(crate::life::VILLAGE, false).unwrap();
            block(seat.stop("world")).unwrap();
        }
        for space in kernel.running() {
            assert!(village_on || space.space().id() == "advisory");
            let at = block(space.wake_at(space.owner(), NOON)).unwrap();
            if space.space().id() == "advisory" {
                assert_eq!(at, Some(At(NOON.0 + 5)));
            }
            drive(seat, &space, At(NOON.0 + 5), &reply);
        }
        assert_eq!(rows(seat, "world").is_empty(), !village_on);
        rows(seat, "space/advisory")
            .into_iter()
            .map(|row| {
                // Its own numbers move with the whole seat. Nothing else may differ.
                let made: Vec<_> = row
                    .proposal
                    .made_from
                    .iter()
                    .map(|s| s.id.clone())
                    .collect();
                let made: Vec<_> = made
                    .into_iter()
                    .filter(|id| !id.starts_with("record:"))
                    .collect();
                (
                    row.key,
                    row.proposal.kind,
                    row.proposal.at,
                    row.proposal.body,
                    made,
                )
            })
            .collect::<Vec<_>>()
    };
    let alone = run(false);
    assert_eq!(run(true), alone);
    let kinds: Vec<_> = alone.iter().map(|row| row.1.as_str()).collect();
    let round = ["space_opinions", "space_advice"];
    assert_eq!(kinds, [&["space_made"][..], &round, &round].concat());
    let advice: Value = serde_json::from_str(&alone[2].3.0).unwrap();
    assert_eq!(advice["by_when"], NOON.0 + support::HOUR);
}

#[test]
fn a_deleted_source_takes_the_advice_along_and_leaves_the_fiction() {
    let place = start(&["world", "space/advisory", "space/stage", "space/songs"]);
    let seat = &place.1;
    let turns = Protocol::Turns { limit: 2 };
    let stage = room(
        seat,
        space("stage", Reality::Fiction, turns),
        vec![matter("play")],
    );
    let songs = space("songs", Reality::Fiction, Protocol::DraftCritiqueRevise);
    let songs = songs.with_withdrawal(Withdrawal::RemoveDerived).unwrap();
    let songs = room(seat, songs, vec![matter("chorus")]);
    let advisory = room(seat, advisory(), vec![matter("move")]);
    // A play may not repeat what it was moved by.
    let play = |run: &Private| match run.label.as_str() {
        "space_advice" => json!({"answer":"The curtain fell.","points":[],"conditions":[],
            "disputes":[],"unknowns":[]}),
        _ => reply(run),
    };
    drive(seat, &stage, NOON, &play);
    drive(seat, &songs, NOON, &reply);
    drive(seat, &advisory, NOON, &reply);
    drive(seat, &support::world(seat), support::END, &day);
    let before = rows(seat, "space/stage");
    let days = rows(seat, "world");
    assert_eq!(before.len(), 4);
    assert!(!days.is_empty());
    for row in &before[1..] {
        assert!(row.proposal.made_from.is_empty());
        let body: Value = serde_json::from_str(&row.proposal.body.0).unwrap();
        assert!(
            body["basis"]
                .as_array()
                .unwrap()
                .contains(&json!("file/contract"))
        );
    }

    place.withdraw("file/contract");
    // The work room keeps only that it exists, and so does the creative room that chose this.
    assert_eq!(kinds(seat, "space/advisory"), ["space_made"]);
    assert_eq!(kinds(seat, "space/songs"), ["space_made"]);
    assert_eq!(rows(seat, "space/stage"), before);
    // Not even the question is left in what stays, once it is withdrawn too.
    place.withdraw("ask");
    let left = json!(
        rows(seat, "space/stage")
            .iter()
            .map(|r| r.proposal.body.0.clone())
            .collect::<Vec<_>>()
    );
    assert_eq!(rows(seat, "space/stage"), before);
    assert!(!left.to_string().contains(&matter("play").question));
    assert_eq!(rows(seat, "world"), days);
    // Nobody writes what was withdrawn a second time.
    assert!(drive(seat, &advisory, NOON, &reply).is_empty());
    assert!(drive(seat, &songs, NOON, &reply).is_empty());
    assert_eq!(kinds(seat, "space/advisory"), ["space_made"]);
}

fn day(run: &Private) -> Value {
    let input: Value = serde_json::from_str(&run.input).unwrap();
    let step = life_step(input["step"].as_str().unwrap());
    let mut answer: Value = serde_json::from_str(&support::answer(&step).0).unwrap();
    if answer.get("made_from").is_some() {
        answer["made_from"] = json!([]);
        answer["post"] = Value::Null;
    }
    answer
}

#[test]
fn a_source_deleted_in_the_middle_ends_the_round_without_another_question() {
    let place = start(&["space/advisory"]);
    let seat = &place.1;
    let advisory = room(seat, advisory(), vec![matter("move")]);
    let mut sent = vec![];
    for _ in 0..2 {
        assert!(step(seat, &advisory, NOON, &reply, &mut sent));
    }
    assert_eq!(sent.len(), 2);
    place.withdraw("file/load");
    assert!(drive(seat, &advisory, NOON, &reply).is_empty());

    // A question that was taken back is never asked.
    let place = start(&["space/advisory"]);
    place.withdraw("ask");
    let advisory = room(&place.1, self::advisory(), vec![matter("move")]);
    assert!(drive(&place.1, &advisory, NOON, &reply).is_empty());
    assert!(rows(&place.1, "space/advisory").is_empty());
}

struct Garden(AtomicU64);
/// Nobody can see the garden.
const FOG: u64 = 99;
/// Fog hides the far end of it.
const HAZE: u64 = 100;
impl Surroundings for Garden {
    fn look(&self, _: At) -> BoxFuture<'_, Result<Look, WorkerError>> {
        Box::pin(async {
            let n = self.0.load(Ordering::SeqCst);
            if n == FOG {
                return Ok(Look::Unknown("fog".into()));
            }
            let hazy = n >= HAZE;
            let n = if hazy { n - HAZE } else { n };
            let sight = (n > 0).then(|| Sight {
                id: format!("state-{}", n % 2),
                text: "The gate is open.".into(),
                sources: vec![src(if n < 10 { "gate" } else { "fence" })],
            });
            Ok(match sight {
                Some(sight) if hazy => Look::Partly(sight, "haze".into()),
                sight => sight.map_or(Look::Nothing, Look::Seen),
            })
        })
    }
    fn expected(&self, now: At) -> Option<At> {
        Some(At(now.0 + 7))
    }
}

#[test]
fn an_observer_records_a_change_once_and_never_asks_a_model() {
    let place = start(&["space/watch"]);
    let seat = &place.1;
    let watch = space("watch", Reality::Real, Protocol::Observe);
    let garden = Arc::new(Garden(AtomicU64::new(0)));
    let observer = Observer::new(
        watch,
        support::owner(),
        Arc::new(seat.clone()),
        garden.clone(),
    )
    .unwrap();
    let mut seen = vec![];
    // Nothing to see, a change, the same again twice, another change and the first state again.
    for state in [0, 1, 1, 3, 2, 1] {
        garden.0.store(state, Ordering::SeqCst);
        assert!(drive(seat, &observer, NOON, &|_| panic!("asked a model")).is_empty());
        seen.push(rows(seat, "space/watch").len());
    }
    // The first change settles what the space is too.
    assert_eq!(seen, [0, 2, 2, 2, 3, 4]);
    let owner = support::owner();
    assert_eq!(
        block(observer.wake_at(&owner, NOON)).unwrap(),
        Some(At(NOON.0 + 7))
    );
    place.withdraw("gate");
    assert_eq!(kinds(seat, "space/watch"), ["space_made"]);
    assert!(drive(seat, &observer, NOON, &|_| panic!()).is_empty());
    // Nothing is left of what was seen, and still the space cannot become fiction.
    let changed = watching(seat, "watch", Reality::Fiction, 11);
    let refused = block(changed.next(&owner, NOON));
    assert!(refused.is_err_and(|e| e.0.contains("settled")));
}

/// Each look with its time, and what the space then has on record about its own sight.
#[test]
fn a_look_that_fails_is_unknown_and_never_taken_for_no_change() {
    let place = start(&["space/watch"]);
    let seat = &place.1;
    let watch = || {
        let garden = Arc::new(Garden(AtomicU64::new(1)));
        let space = space("watch", Reality::Real, Protocol::Observe);
        let of = Arc::new(seat.clone());
        let observer = Observer::new(space, support::owner(), of, garden.clone());
        (observer.unwrap(), garden)
    };
    let (observer, garden) = watch();
    let look = |observer: &Observer, garden: &Garden, state, at| {
        garden.0.store(state, Ordering::SeqCst);
        drive(seat, observer, At(at), &|_| panic!("asked a model"));
        let rows = rows(seat, "space/watch");
        let last: Value = serde_json::from_str(&rows.last().unwrap().proposal.body.0).unwrap();
        (
            rows.len(),
            last["watch"].clone(),
            last["last_ok_at"].clone(),
        )
    };
    assert_eq!(look(&observer, &garden, 1, 10).0, 2);
    // Nothing changed, which needs no record. It still counts as the last good look.
    assert_eq!(look(&observer, &garden, 1, 20).0, 2);
    let blind = (3, json!("unknown"), json!(20));
    assert_eq!(look(&observer, &garden, FOG, 30), blind);
    // However often it fails, it is said once and the last good look stays what it was.
    assert_eq!(look(&observer, &garden, FOG, 40), blind);
    let (next, garden) = watch();
    assert_eq!(look(&next, &garden, FOG, 50), blind, "after a restart");
    let back = (4, json!("ok"), json!(60));
    assert_eq!(look(&next, &garden, 1, 60), back);
    assert_eq!(look(&next, &garden, 1, 70), back);
    assert_eq!(
        look(&next, &garden, FOG, 80),
        (5, json!("unknown"), json!(70))
    );
    // A change that came meanwhile says that it sees again.
    assert_eq!(look(&next, &garden, 2, 90).0, 6);
    assert_eq!(look(&next, &garden, 2, 91).0, 6);
    assert_eq!(
        look(&next, &garden, FOG, 92),
        (7, json!("unknown"), json!(91))
    );
}

#[test]
fn a_part_that_cannot_be_seen_is_unknown_and_hides_no_change_of_the_rest() {
    let place = start(&["space/watch"]);
    let seat = &place.1;
    let space = space("watch", Reality::Real, Protocol::Observe);
    let garden = Arc::new(Garden(AtomicU64::new(0)));
    let of = Arc::new(seat.clone());
    let observer = Observer::new(space, support::owner(), of, garden.clone()).unwrap();
    let look = |state, at| {
        garden.0.store(state, Ordering::SeqCst);
        drive(seat, &observer, At(at), &|_| panic!("asked a model"));
        let bodies = rows(seat, "space/watch").into_iter();
        let bodies = bodies.map(|row| serde_json::from_str(&row.proposal.body.0).unwrap());
        bodies.collect::<Vec<Value>>()
    };
    assert_eq!(look(1, 10).len(), 2);
    let hazy = look(HAZE + 1, 20);
    let unknown = &hazy[2];
    assert_eq!(
        (&unknown["watch"], &unknown["why"], &unknown["last_ok_at"]),
        (&json!("unknown"), &json!("haze"), &json!(10))
    );
    assert_eq!(look(HAZE + 1, 30), hazy);
    // What can be seen goes on, and still not everything was seen.
    let changed = look(HAZE + 2, 40);
    assert_eq!((changed.len(), &changed[3]["unseen"]), (4, &json!("haze")));
    assert_eq!(look(HAZE + 2, 50), changed);
    let clear = look(2, 60);
    assert_eq!((clear.len(), &clear[4]["watch"]), (5, &json!("ok")));
    // The last good look was the one before the haze.
    let again = look(FOG, 70);
    assert_eq!(again[5]["last_ok_at"], 60);
}

#[test]
fn a_space_that_never_saw_anything_says_so() {
    let place = start(&["space/watch"]);
    let observer = watching(&place.1, "watch", Reality::Real, FOG);
    drive(&place.1, &observer, NOON, &|_| panic!("asked a model"));
    let rows = rows(&place.1, "space/watch");
    let last: Value = serde_json::from_str(&rows[1].proposal.body.0).unwrap();
    assert_eq!(
        (&last["watch"], &last["last_ok_at"]),
        (&json!("unknown"), &Value::Null)
    );
    assert_eq!(last["why"], "fog");
}

fn watching(seat: &Seat, id: &str, reality: Reality, state: u64) -> Observer {
    let garden = Arc::new(Garden(AtomicU64::new(state)));
    let space = space(id, reality, Protocol::Observe);
    Observer::new(space, support::owner(), Arc::new(seat.clone()), garden).unwrap()
}

#[test]
fn a_fictional_observer_keeps_that_something_changed_and_not_what_was_seen() {
    let place = start(&["space/wood"]);
    let seat = &place.1;
    let observer = watching(seat, "wood", Reality::Fiction, 1);
    drive(seat, &observer, NOON, &|_| panic!("asked a model"));
    let before = rows(seat, "space/wood");
    let last: Value = serde_json::from_str(&before[1].proposal.body.0).unwrap();
    assert_eq!(last["basis"], json!(["gate"]));
    assert!(!last.to_string().contains("The gate is open."));
    place.withdraw("gate");
    assert_eq!(rows(seat, "space/wood"), before);
}

/// Voices that rest on `said` for as long as it stands.
struct Rests(Mutex<Vec<String>>);
impl Voices for Rests {
    fn read<'a>(&'a self, scene: &'a Scene) -> BoxFuture<'a, Result<Vec<Voice>, WorkerError>> {
        let mut read = self.0.lock().unwrap();
        let (perspective, sources) = match read.is_empty() {
            true => ("Calls them captain.", vec![src("said")]),
            false => ("", vec![]),
        };
        read.push(scene.id.clone());
        let voice = |agent: &String| Voice {
            agent: agent.clone(),
            perspective: perspective.into(),
            sources: sources.clone(),
            ..Voice::default()
        };
        let voices = scene.agents.iter().map(voice).collect();
        Box::pin(async move { Ok(voices) })
    }
    fn ended<'a>(&'a self, _: &'a Ended) -> BoxFuture<'a, Result<(), WorkerError>> {
        Box::pin(async { Ok(()) })
    }
}

#[test]
fn a_voice_loses_what_is_withdrawn_in_the_middle_of_a_scene() {
    let place = start(&["space/talk", "world"]);
    let seat = &place.1;
    let turns = Protocol::Turns { limit: 4 };
    let talk = space("talk", Reality::Fiction, turns);
    let voices = Arc::new(Rests(Mutex::default()));
    let talk = room(seat, talk, vec![matter("talk")]).with_voices(voices.clone());
    let world_voices = Arc::new(Rests(Mutex::default()));
    let world = support::world(seat).with_voices(world_voices.clone());
    let mut sent = vec![];
    let quiet = |run: &Private| json!({"say":"Go on.","evidence":[],"done":run.label.is_empty()});
    for _ in 0..3 {
        assert!(step(seat, &talk, NOON, &quiet, &mut sent));
    }
    assert_eq!(voices.0.lock().unwrap().len(), 1);
    // An answer to a request that still had it is not written either.
    let owner = support::owner();
    let Some(Todo::Ask(asked, _)) = block(talk.next(&owner, NOON)).unwrap() else {
        panic!("expected a turn");
    };
    assert!(asked.basis.contains(&src("said")));
    let mut planned = vec![];
    for _ in 0..2 {
        assert!(step(seat, &world, support::END, &day, &mut planned));
    }
    let knows = |run: &Private| format!("{}{}", run.instructions, run.input).contains("captain");
    assert!(sent.iter().all(knows) && planned.iter().all(knows));
    assert!(!planned.is_empty());

    place.withdraw("said");
    let (before, planned_before) = (sent.len(), planned.len());
    assert!(step(seat, &talk, NOON, &quiet, &mut sent));
    assert!(step(seat, &world, support::END, &day, &mut planned));
    assert!(!sent[before..].iter().any(knows));
    assert!(!planned[planned_before..].iter().any(knows));
    assert_eq!(voices.0.lock().unwrap().len(), 2, "read once more");
}

/// Someone whose perspective rests on `who` and whose tone rests on `said`.
struct Felt;
impl Voices for Felt {
    fn read<'a>(&'a self, scene: &'a Scene) -> BoxFuture<'a, Result<Vec<Voice>, WorkerError>> {
        let voice = |agent: &String| Voice {
            agent: agent.clone(),
            perspective: "Counts first.".into(),
            tone: "Short, today.".into(),
            sources: vec![src("who")],
            feelings: vec![src("said")],
            ..Voice::default()
        };
        let voices = scene.agents.iter().map(voice).collect();
        Box::pin(async move { Ok(voices) })
    }
    fn ended<'a>(&'a self, _: &'a Ended) -> BoxFuture<'a, Result<(), WorkerError>> {
        Box::pin(async { Ok(()) })
    }
}

#[test]
fn a_mood_that_is_withdrawn_takes_no_work_along() {
    for (reality, felt) in [(Reality::Real, false), (Reality::Fiction, true)] {
        let place = start(&["space/any"]);
        let seat = &place.1;
        let any = || {
            let any = space("any", reality, Protocol::BlindRound);
            let any = any.with_withdrawal(Withdrawal::RemoveDerived).unwrap();
            room(seat, any, vec![matter("move"), matter("next")]).with_voices(Arc::new(Felt))
        };
        let mut sent = vec![];
        let first = any();
        for _ in 0..3 {
            assert!(step(seat, &first, NOON, &reply, &mut sent));
        }
        let before = rows(seat, "space/any");
        for row in &before[1..] {
            assert!(row.proposal.made_from.contains(&src("who")));
            assert_eq!(row.proposal.made_from.contains(&src("said")), felt);
        }
        // Not an answer on its way either.
        let next = block(first.next(&support::owner(), NOON)).unwrap();
        let Some(Todo::Ask(asked, _)) = next else {
            panic!("expected the next opinions");
        };
        assert_eq!(asked.basis.contains(&src("said")), felt);
        place.withdraw("said");
        let left = rows(seat, "space/any");
        assert_eq!(left.len(), if felt { 1 } else { before.len() });
        // They go on as who they are, without the tone.
        let mut later = vec![];
        drive(seat, &any(), NOON, &|run: &Private| {
            assert!(!run.instructions.contains("Short, today."));
            reply(run)
        });
        step(seat, &any(), NOON, &reply, &mut later);
    }
}

#[test]
fn an_end_is_told_once_even_if_a_later_one_is_withdrawn() {
    let place = start(&["space/advisory"]);
    let seat = &place.1;
    let voices = Told::new(&[]);
    let mut later = matter("later");
    later.at = At(NOON.0 + 1);
    later.source = Some(src("later"));
    let room = room(seat, advisory(), vec![matter("move"), later]).with_voices(voices.clone());
    let end = At(NOON.0 + 1);
    drive(seat, &room, end, &reply);
    let told = || -> Vec<_> {
        let ended = voices.ended.lock().unwrap();
        ended.iter().map(|e| e.scene.id.clone()).collect()
    };
    let both = ["space/advisory/move", "space/advisory/later"];
    assert_eq!(told(), both);
    place.withdraw("later");
    drive(seat, &room, end, &reply);
    assert_eq!(told(), both);
}

#[test]
fn a_room_with_nothing_due_asks_and_writes_nothing() {
    let place = start(&["space/advisory"]);
    let seat = &place.1;
    let quiet = room(seat, advisory(), vec![]);
    assert!(drive(seat, &quiet, NOON, &reply).is_empty());
    let early = room(seat, advisory(), vec![matter("move")]);
    assert!(drive(seat, &early, At(NOON.0 - 1), &reply).is_empty());
    assert!(rows(seat, "space/advisory").is_empty());
    assert_eq!(drive(seat, &early, NOON, &reply).len(), 3);
    // A finished matter stays in the agenda and costs nothing more, also after a restart.
    assert!(drive(seat, &early, NOON, &reply).is_empty());
    let again = room(seat, advisory(), vec![matter("move")]);
    assert!(drive(seat, &again, support::END, &reply).is_empty());
}

#[test]
fn nobody_in_a_blind_round_is_shown_what_another_has_or_says() {
    let place = start(&["space/advisory"]);
    let advisory = room(&place.1, advisory(), vec![matter("move")]);
    let sent = drive(&place.1, &advisory, NOON, &reply);
    let [ada, ben, advice] = sent.as_slice() else {
        panic!("{}", sent.len())
    };
    for (run, own, other) in [(ada, FEE, TRAFFIC), (ben, TRAFFIC, FEE)] {
        let all = format!("{}{}", run.instructions, run.input);
        assert!(all.contains(own) && !all.contains(other));
        assert!(!all.contains("-answer"));
    }
    assert!(!ada.input.contains("ben") && !ben.input.contains("ada"));
    for all in [FEE, TRAFFIC, "ada-answer", "ben-answer"] {
        assert!(advice.input.contains(all));
    }
    assert!(ada.input.contains("1970-01-01 13:00 UTC"));
}

#[test]
fn a_point_counts_as_grounded_only_with_words_from_evidence_its_author_had() {
    let place = start(&["space/advisory"]);
    let point = |evidence: &str, quote: &str| json!({"claim":"So.","evidence":[evidence],"quote":quote,"grounded":true});
    let answer = |run: &Private| {
        let mut answer = reply(run);
        answer["points"] = json!([
            point("contract", "a  FEE of 300\neuros"),
            point("contract", "a fee of 500 euros"),
            point("load", "handled 40 requests"),
            point("contract", "handled 40 requests"),
            point("invented", "a fee of 300 euros"),
            point("contract", "a"),
            point("contract", ""),
        ]);
        answer
    };
    let advisory = room(&place.1, advisory(), vec![matter("move")]);
    drive(&place.1, &advisory, NOON, &answer);
    let rows = rows(&place.1, "space/advisory");
    let opinions: Value = serde_json::from_str(&rows[1].proposal.body.0).unwrap();
    let grounded = |points: &Value| -> Vec<_> {
        let points = points.as_array().unwrap().iter();
        points.map(|p| p["grounded"].as_bool().unwrap()).collect()
    };
    let (no, yes) = (false, true);
    let of = |i: usize| grounded(&opinions["opinions"][i]["points"]);
    assert_eq!(of(0), [yes, no, no, no, no, no, no]);
    assert_eq!(of(1), [no, no, yes, no, no, no, no]);
    let advice = Advice::of(&rows[2]).unwrap();
    let all: Vec<_> = advice.points.iter().map(|p| p.grounded).collect();
    assert_eq!(all, [yes, no, yes, no, no, no, no]);
}

#[test]
fn members_with_the_same_evidence_are_all_asked() {
    let place = start(&["space/advisory"]);
    let mut same = matter("move");
    same.evidence.iter_mut().for_each(|e| e.to.clear());
    let advisory = room(&place.1, advisory(), vec![same]);
    assert!(!drive(&place.1, &advisory, NOON, &reply).is_empty());
    let kinds = kinds(&place.1, "space/advisory");
    assert_eq!(kinds, ["space_made", "space_opinions", "space_advice"]);
}

#[test]
fn what_a_room_agrees_on_is_a_proposal_and_a_play_is_no_advice() {
    for reality in [Reality::Real, Reality::Fiction] {
        for protocol in [
            Protocol::BlindRound,
            Protocol::Turns { limit: 2 },
            Protocol::DraftCritiqueRevise,
        ] {
            let place = start(&["space/any"]);
            let any = space("any", reality, protocol);
            let any = any.with_withdrawal(Withdrawal::RemoveDerived).unwrap();
            let any = room(&place.1, any, vec![matter("move")]);
            let sent = drive(&place.1, &any, NOON, &reply);
            // Nothing it asks can act, and nobody is asked to vote.
            assert!(sent.iter().all(|run| run.looks.is_empty()));
            let rows = rows(&place.1, "space/any");
            for row in &rows {
                assert!(row.proposal.kind.starts_with("space_"));
                let body: Value = serde_json::from_str(&row.proposal.body.0).unwrap();
                assert_eq!(body["standing"], "proposal");
                assert_eq!(body["reality"], json!(reality));
                for field in ["votes", "approved", "permission", "task"] {
                    assert!(body.get(field).is_none(), "{field}");
                }
            }
            let advice = rows.iter().filter_map(Advice::of).count();
            let advises = protocol != Protocol::DraftCritiqueRevise;
            assert_eq!(advice, usize::from(reality == Reality::Real && advises));
        }
    }
    // Nor is anything that happened in a village.
    let place = start(&["world"]);
    drive(&place.1, &support::world(&place.1), support::END, &day);
    assert!(
        rows(&place.1, "world")
            .iter()
            .all(|row| Advice::of(row).is_none())
    );
}

#[test]
fn the_reality_of_a_space_never_changes() {
    let place = start(&["space/any"]);
    let any = |reality| {
        let any = space("any", reality, Protocol::BlindRound);
        let any = any.with_withdrawal(Withdrawal::RemoveDerived).unwrap();
        room(&place.1, any, vec![matter("move"), matter("next")])
    };
    let mut sent = vec![];
    assert!(step(
        &place.1,
        &any(Reality::Fiction),
        NOON,
        &reply,
        &mut sent
    ));
    let refused = block(any(Reality::Real).next(&support::owner(), NOON));
    assert!(refused.is_err_and(|e| e.0.contains("settled")));
    assert!(advisory().with_withdrawal(Withdrawal::Keep).is_err());

    let mut kernel = Kernel::default();
    let real = space("village", Reality::Real, Protocol::Turns { limit: 2 });
    let world = || support::world(&place.1);
    assert!(
        kernel
            .attach(real, true, support::owner(), world())
            .is_err()
    );
    kernel
        .attach(village(), true, support::owner(), world())
        .unwrap();
    assert!(
        kernel
            .attach(village(), true, support::owner(), world())
            .is_err()
    );
    assert!(kernel.switch("nowhere", true).is_err());
}

#[test]
fn how_someone_feels_and_sounds_never_reaches_work() {
    for (reality, felt) in [(Reality::Real, false), (Reality::Fiction, true)] {
        let place = start(&["space/any"]);
        let voices = Told::new(&[("ada", "Reads the small print."), ("ben", "Counts first.")]);
        let any = space("any", reality, Protocol::Turns { limit: 4 });
        let any = any.with_withdrawal(Withdrawal::RemoveDerived).unwrap();
        let any = room(&place.1, any, vec![matter("move")]).with_voices(voices.clone());
        let sent = drive(&place.1, &any, NOON, &reply);
        assert_eq!(sent.len(), 5);
        assert!(sent[0].instructions.contains("Reads the small print."));
        for run in &sent[..4] {
            let all = format!("{}{}", run.instructions, run.input);
            for feeling in ["-tone", "-closeness", "-spoke"] {
                assert_eq!(all.contains(feeling), felt, "{feeling}");
            }
        }
        // Once at the start and once at the end, however many turns there were.
        assert_eq!(voices.read.lock().unwrap().len(), 1);
        let ended = voices.ended.lock().unwrap();
        assert_eq!(ended.len(), 1);
        assert_eq!(ended[0].scene, voices.read.lock().unwrap()[0]);
        assert_eq!(ended[0].scene.reality, reality);
        assert_eq!(ended[0].what.as_deref(), Some("Leave on the 15th."));
    }
}

#[test]
fn familiar_colleagues_sound_it_while_they_talk_and_judge_as_strangers_do() {
    const MANNER: &str = "How you talk with the others here.";
    let protocols = [
        Protocol::BlindRound,
        Protocol::Turns { limit: 4 },
        Protocol::DraftCritiqueRevise,
    ];
    for protocol in protocols {
        let run = |familiar: bool| {
            let place = start(&["space/any"]);
            let any = space("any", Reality::Real, protocol);
            let who = &[("ada", "Reads the small print."), ("ben", "Counts first.")];
            let voices = Told::with(who, familiar);
            let any = room(&place.1, any, vec![matter("move")]).with_voices(voices);
            drive(&place.1, &any, NOON, &reply)
        };
        let (near, far) = (run(true), run(false));
        assert_eq!(near.len(), far.len());
        for (near, far) in near.iter().zip(&far) {
            assert_eq!(near.input, far.input);
            assert!(!far.instructions.contains(MANNER));
            if near.label != "space_turn" {
                // Opinions, drafts, critique and the decision keep every byte.
                assert_eq!(near.instructions, far.instructions, "{}", near.label);
                continue;
            }
            // A turn differs by the manner alone, which stands at the very end.
            let at = near.instructions.find(MANNER).unwrap();
            let (front, manner) = near.instructions.split_at(at);
            assert!(manner.contains("-at-work") && !manner.contains("-closeness"));
            assert_eq!(front.trim_end(), far.instructions);
        }
    }
}

#[test]
fn a_dialogue_ends_when_everyone_is_done_or_at_its_limit() {
    for (done, turns) in [(false, 5), (true, 2)] {
        let place = start(&["space/talk"]);
        let talk = space("talk", Reality::Real, Protocol::Turns { limit: 5 });
        let talk = room(&place.1, talk, vec![matter("move")]);
        let answer = |run: &Private| {
            let mut answer = reply(run);
            if run.label == "space_turn" {
                answer["done"] = json!(done);
            }
            answer
        };
        let sent = drive(&place.1, &talk, NOON, &answer);
        assert_eq!(sent.len(), turns + 1);
        assert!(sent[1].input.contains("ada-line") && sent[1].lane.0.ends_with("/ben"));
        assert!(!sent[1].input.contains(FEE), "what only ada has");
        // An id its speaker never saw is no evidence.
        let turn: Value =
            serde_json::from_str(&rows(&place.1, "space/talk")[2].proposal.body.0).unwrap();
        assert_eq!(
            (turn["by"].as_str(), &turn["evidence"]),
            (Some("ben"), &json!([]))
        );
    }
}

/// A product that lets one member answer and finds that the others have nothing to add.
struct Only(&'static str, Mutex<Vec<String>>);

impl super::Floor for Only {
    fn reaction<'a>(
        &'a self,
        opening: super::Opening<'a>,
    ) -> psys_outlets::BoxFuture<'a, Option<crate::life::group::Reaction>> {
        self.1.lock().unwrap().push(opening.evidence.to_owned());
        let warranted = opening.agent == self.0;
        Box::pin(async move {
            Some(crate::life::group::Reaction {
                relevance: 1.0,
                warranted,
            })
        })
    }
}

fn trio(seat: &Seat, limit: u32) -> Room {
    let mut matter = matter("move");
    matter.evidence.push(evidence(
        "vault",
        "The spare key lies under the mat.",
        &["cleo"],
    ));
    Room::new(
        space("talk", Reality::Real, Protocol::Turns { limit }),
        support::owner(),
        vec!["ada".into(), "ben".into(), "cleo".into()],
        Arc::new(seat.clone()),
        CallProfile::new("scripted", "low"),
        Arc::new(vec![matter]),
    )
    .unwrap()
}

fn lanes(sent: &[Private]) -> Vec<String> {
    let turns = sent.iter().filter(|run| run.label == "space_turn");
    turns
        .map(|run| run.lane.0.rsplit('/').next().unwrap().to_owned())
        .collect()
}

#[test]
fn in_a_group_one_speaks_at_a_time_and_a_third_is_never_shut_out() {
    let place = start(&["space/talk"]);
    let talk = trio(&place.1, 12);
    // Ada and Ben only ever call each other.
    let answer = |run: &Private| {
        let mut answer = reply(run);
        if run.label == "space_turn" {
            let other = if run.lane.0.ends_with("/ada") {
                "Ben"
            } else {
                "Ada"
            };
            answer["say"] = json!(format!("{other}, what do you say?"));
        }
        answer
    };
    let sent = drive(&place.1, &talk, NOON, &answer);
    let order = lanes(&sent);
    assert_eq!(order.len(), 12, "the limit still ends it");
    assert!(order.windows(2).all(|pair| pair[0] != pair[1]), "{order:?}");
    assert_eq!(order[..6], ["ada", "ben", "ada", "ben", "cleo", "ada"]);
    for who in ["ada", "ben", "cleo"] {
        let turns = order.iter().filter(|id| *id == who).count();
        assert!((2..=5).contains(&turns), "{who} {turns} of {order:?}");
    }
    // One record for each turn, and the seat takes no second answer for it.
    let turns: Vec<_> = rows(&place.1, "space/talk")
        .into_iter()
        .filter(|row| row.proposal.kind == "space_turn")
        .map(|row| row.key.0)
        .collect();
    let keys: Vec<_> = (1..=12).map(|n| format!("move/turn/{n}")).collect();
    assert_eq!(turns, keys);
}

#[test]
fn what_only_one_of_a_group_knows_reaches_nobody_else() {
    let place = start(&["space/talk"]);
    let only = Arc::new(Only("cleo", Mutex::default()));
    let talk = trio(&place.1, 6).with_floor(only.clone());
    let sent = drive(&place.1, &talk, NOON, &reply);
    for run in sent.iter().filter(|run| run.label == "space_turn") {
        let me = run.lane.0.rsplit('/').next().unwrap();
        for (owner, secret) in [("ada", FEE), ("ben", TRAFFIC), ("cleo", "under the mat")] {
            assert_eq!(run.input.contains(secret), me == owner, "{me} {secret}");
        }
    }
    // Nor does whoever decides the order read it.
    let asked = only.1.lock().unwrap();
    assert!(!asked.is_empty());
    for evidence in &*asked {
        for secret in [FEE, TRAFFIC, "under the mat", "contract"] {
            assert!(!evidence.contains(secret), "{evidence}");
        }
    }
}

#[test]
fn a_group_goes_on_only_while_someone_has_something_to_add() {
    // Cleo is the first to add something. The others are heard once, then it is over.
    let place = start(&["space/talk"]);
    let talk = trio(&place.1, 50).with_floor(Arc::new(Only("cleo", Mutex::default())));
    let sent = drive(&place.1, &talk, NOON, &reply);
    assert_eq!(lanes(&sent), ["cleo", "ada", "cleo", "ben", "cleo"]);
    assert_eq!(sent.last().unwrap().label, "space_advice");

    // Each passes in turn, and nobody is asked twice about the same words.
    let place = start(&["space/talk"]);
    let talk = trio(&place.1, 50);
    let answer = |run: &Private| {
        let mut answer = reply(run);
        if run.label == "space_turn" && !run.lane.0.ends_with("/ada") {
            answer["done"] = json!(true);
        }
        answer
    };
    let sent = drive(&place.1, &talk, NOON, &answer);
    assert_eq!(lanes(&sent), ["ada", "ben", "cleo"]);
    assert_eq!(
        kinds(&place.1, "space/talk").last().unwrap(),
        "space_advice"
    );
    // It is over for good, also for a room that is opened again.
    assert!(drive(&place.1, &trio(&place.1, 50), NOON, &reply).is_empty());
}

#[test]
fn a_turn_that_is_asked_again_goes_to_the_same_speaker() {
    /// Finds somebody else each time.
    struct Fickle(AtomicU64);
    impl super::Floor for Fickle {
        fn reaction<'a>(
            &'a self,
            _: super::Opening<'a>,
        ) -> psys_outlets::BoxFuture<'a, Option<crate::life::group::Reaction>> {
            let n = self.0.fetch_add(1, Ordering::Relaxed);
            Box::pin(async move {
                Some(crate::life::group::Reaction {
                    relevance: 1.0 / (1 + (n * 7) % 5) as f64,
                    warranted: n.is_multiple_of(2),
                })
            })
        }
    }
    let place = start(&["space/talk"]);
    let talk = trio(&place.1, 6).with_floor(Arc::new(Fickle(AtomicU64::new(0))));
    let mut sent = vec![];
    step(&place.1, &talk, NOON, &reply, &mut sent);
    let owner = support::owner();
    let lane = || match block(talk.next(&owner, NOON)).unwrap() {
        Some(Todo::Ask(_, runs)) => runs.first.lane.0.clone(),
        _ => panic!("expected a turn"),
    };
    let first = lane();
    for _ in 0..8 {
        assert_eq!(lane(), first);
    }
}

#[test]
fn what_a_room_came_to_can_be_read_and_goes_with_its_question() {
    let place = start(&["space/talk"]);
    let ended = Arc::new(AtomicU64::new(0));
    let bell = ended.clone();
    let talk = trio(&place.1, 3).on_ended(move || {
        bell.fetch_add(1, Ordering::SeqCst);
    });
    let minutes = Minutes::new(
        talk.space().clone(),
        support::owner(),
        Arc::new(place.1.clone()),
    );
    let all = || block(minutes.all()).unwrap();
    assert!(all().is_empty());
    // It is open as soon as somebody spoke, and it already says what it is about.
    for _ in 0..2 {
        assert!(step(&place.1, &talk, NOON, &reply, &mut vec![]));
    }
    let open = all();
    assert_eq!((open.len(), &open[0].end), (1, &None));
    assert_eq!(open[0].question.as_deref(), Some(&*matter("move").question));
    assert_eq!(ended.load(Ordering::SeqCst), 0);

    drive(&place.1, &talk, NOON, &reply);
    assert_eq!(ended.load(Ordering::SeqCst), 1, "told once");
    let over = all();
    let [
        Minute {
            end: Some(End::Advice(advice)),
            sources,
            ..
        },
    ] = &*over
    else {
        panic!("{over:?}");
    };
    assert!(!advice.answer.is_empty());
    let source = matter("move").source.unwrap();
    assert!(sources.contains(&source));
    place.withdraw(&source.id);
    assert!(all().is_empty());
}

#[test]
fn drafts_stay_private_until_written_and_each_revises_their_own() {
    let place = start(&["space/songs"]);
    let songs = space("songs", Reality::Fiction, Protocol::DraftCritiqueRevise);
    let songs = room(&place.1, songs, vec![matter("chorus")]);
    let sent = drive(&place.1, &songs, NOON, &reply);
    assert_eq!(sent.len(), 6);
    let has = |i: usize, text: &str| sent[i].input.contains(text);
    assert!(!has(0, "-draft") && !has(1, "-draft"));
    assert!(has(2, "ben-draft") && !has(2, "ada-draft"));
    assert!(has(3, "ada-draft") && !has(3, "ben-draft"));
    // Nobody hears notes that they wrote about themselves, or another's revision.
    assert!(
        has(4, "ada-draft") && has(4, "ben-note") && !has(4, "ada-note") && !has(4, "ben-draft")
    );
    assert!(
        has(5, "ben-draft") && has(5, "ada-note") && !has(5, "ben-note") && !has(5, "ada-draft")
    );
    let last = rows(&place.1, "space/songs").pop().unwrap();
    let body: Value = serde_json::from_str(&last.proposal.body.0).unwrap();
    assert_eq!(body["drafts"].as_array().unwrap().len(), 2);
}

#[test]
fn an_event_that_outlives_its_source_cannot_quote_it() {
    let place = start(&["space/stage"]);
    let stage = space("stage", Reality::Fiction, Protocol::BlindRound);
    let stage = room(&place.1, stage, vec![matter("play")]);
    let mut sent = vec![];
    // The quotes are looked up, then left out.
    for _ in 0..2 {
        assert!(step(&place.1, &stage, NOON, &reply, &mut sent));
    }
    let last = rows(&place.1, "space/stage").pop().unwrap();
    assert!(!last.proposal.body.0.contains("300 euros"));
    assert!(last.proposal.body.0.contains(r#""grounded":true"#));
    let owner = support::owner();
    let Some(Todo::Ask(step, runs)) = block(stage.next(&owner, NOON)).unwrap() else {
        panic!("expected the comparison");
    };
    let mut answer = reply(&runs.first);
    answer["answer"] = json!(format!("They read: {FEE}"));
    let answer = Json(answer.to_string());
    let asked = [Asked {
        run: &runs.first,
        answer: &answer,
    }];
    assert!(stage.read(&step, &asked).is_err());
}

#[test]
fn each_space_has_its_own_way_with_missed_time() {
    let missed = |policy: Missed, now: u64| {
        let place = start(&["space/advisory"]);
        let matters = [("a", 0), ("b", 10), ("c", 20)].map(|(id, at)| Matter {
            cause: None,
            at: At(NOON.0 + at),
            ..matter(id)
        });
        let advisory = room(&place.1, advisory().with_missed(policy), matters.into());
        let sent = drive(&place.1, &advisory, At(NOON.0 + now), &reply);
        let over = rows(&place.1, "space/advisory").into_iter();
        let over: String = over
            .filter_map(|row| match row.proposal.kind.as_str() {
                "space_advice" => Some(row.key.0[..1].to_owned()),
                "space_missed" => Some(format!("-{}", &row.key.0[..1])),
                _ => None,
            })
            .collect();
        assert_eq!(
            sent.len(),
            3 * over
                .replace("-a", "")
                .replace("-b", "")
                .replace("-c", "")
                .len()
        );
        over
    };
    assert_eq!(missed(Missed::CatchUp, 1000), "abc");
    // Once is once, whether the others are a moment or a year late.
    for late in [21, 50, 1000, 400 * 24 * 60 * 60 * 1000] {
        assert_eq!(missed(Missed::Once, late), "-a-bc");
    }
    // What is due now was not missed, so the newest of what was is still made up for.
    assert_eq!(missed(Missed::Once, 20), "-abc");
    assert_eq!(missed(Missed::Once, 10), "ab");
    assert_eq!(missed(Missed::Skip { after_ms: 100 }, 1000), "-a-b-c");
    assert_eq!(missed(Missed::Skip { after_ms: 100 }, 115), "-a-bc");
}

#[test]
fn a_question_nobody_can_answer_ends_and_holds_nothing_up() {
    let place = start(&["space/advisory"]);
    let advisory = room(&place.1, advisory(), vec![matter("a"), matter("b")]);
    let mut sent = vec![];
    assert!(step(&place.1, &advisory, NOON, &reply, &mut sent));
    let owner = support::owner();
    let todo = block(advisory.next(&owner, NOON)).unwrap().unwrap();
    let hopeless = support::step(&todo).clone();
    let Claimed::Yours(claim) = block(place.1.claim(hopeless.clone(), NOON, 10, 3)).unwrap() else {
        panic!("claim denied")
    };
    block(place.1.commit(claim, advisory.give_up(&hopeless))).unwrap();
    assert_eq!(drive(&place.1, &advisory, NOON, &reply).len(), 3);
    let last: Vec<_> = kinds(&place.1, "space/advisory");
    assert_eq!(
        last,
        [
            "space_made",
            "space_gave_up",
            "space_opinions",
            "space_advice"
        ]
    );
}

#[test]
fn a_room_refuses_what_it_could_not_keep_apart() {
    let place = start(&["space/advisory"]);
    let refused = |change: &dyn Fn(&mut Vec<Matter>)| {
        let mut matters = vec![matter("a")];
        change(&mut matters);
        let room = room(&place.1, advisory(), matters);
        block(room.next(&support::owner(), NOON)).is_err()
    };
    assert!(!refused(&|_| {}));
    assert!(refused(&|m| m.push(matter("a"))));
    assert!(refused(&|m| m[0].id = "a/b".into()));
    assert!(refused(&|m| m[0].id = "made".into()));
    assert!(refused(&|m| m[0].question = " ".into()));
    assert!(refused(&|m| m[0].evidence[0].to = vec!["eve".into()]));
    assert!(refused(&|m| m[0].evidence[1].id = "contract".into()));
    let new = |space, members: &[&str]| {
        Room::new(
            space,
            support::owner(),
            members.iter().map(|id| (*id).into()).collect(),
            Arc::new(place.1.clone()),
            CallProfile::new("scripted", "low"),
            Arc::new(Vec::new()),
        )
    };
    assert!(new(advisory(), &["ada"]).is_err());
    assert!(new(advisory(), &["ada", "ada"]).is_err());
    let watch = space("watch", Reality::Real, Protocol::Observe);
    assert!(new(watch, &["ada", "ben"]).is_err());
    assert!(Space::new("a/b", Reality::Real, Protocol::BlindRound).is_err());
    assert!(Space::new("a", Reality::Real, Protocol::Turns { limit: 0 }).is_err());
}

#[test]
fn a_planned_meeting_hears_its_people_once_and_tells_its_end_once() {
    let place = start(&["world"]);
    let voices = Told::new(&[("reed", "Records tides."), ("kite", "Draws maps.")]);
    let world = support::world(&place.1).with_voices(voices.clone());
    let sent = drive(&place.1, &world, support::END, &day);
    assert_eq!(sent.len(), 5);
    assert!(sent.iter().all(|run| run.input.contains("Records tides.")));
    let scenes: Vec<_> = voices
        .read
        .lock()
        .unwrap()
        .iter()
        .map(|s| s.id.clone())
        .collect();
    assert_eq!(
        scenes,
        [
            "meet/kite+reed@32400000",
            "day/reed/named/watch/54000000",
            "day/reed/named/watch/close",
        ]
    );
    let ended = voices.ended.lock().unwrap().clone();
    assert_eq!(ended.len(), 1);
    // Whoever keeps the voices reads the same from the record.
    let kept: Vec<_> = rows(&place.1, "world")
        .iter()
        .filter_map(Ended::of)
        .collect();
    assert_eq!(kept, ended);
    assert_eq!(ended[0].scene.reality, Reality::Fiction);
    assert_eq!(
        ended[0].what.as_deref(),
        Some("The agents compared charts.")
    );
    assert_eq!(ended[0].spoke[0].how, "Careful eye.");
    // A new process tells the last one again under the same id.
    let world = support::world(&place.1).with_voices(voices.clone());
    drive(&place.1, &world, support::END, &day);
    assert_eq!(voices.ended.lock().unwrap()[1..], ended[..]);
}

/// Memories that count how often they were asked for. Like a remote store, they need a moment
/// to be read.
struct Counted(Mutex<Vec<String>>, AtomicU64);
impl crate::Memories for Counted {
    fn prepare<'a>(&'a self, characters: &'a [Owner]) -> BoxFuture<'a, ()> {
        assert_eq!(characters.len(), 2);
        let mut waited = false;
        Box::pin(std::future::poll_fn(move |cx| {
            if std::mem::replace(&mut waited, true) {
                self.1.fetch_add(1, Ordering::SeqCst);
                return std::task::Poll::Ready(());
            }
            cx.waker().wake_by_ref();
            std::task::Poll::Pending
        }))
    }
    fn recall<'a>(
        &'a self,
        character: &'a Owner,
        _: At,
    ) -> BoxFuture<'a, Result<Option<crate::Memory>, WorkerError>> {
        assert_eq!(
            self.1.load(Ordering::SeqCst),
            1,
            "read before anyone is recalled"
        );
        self.0.lock().unwrap().push(character.agent().into());
        Box::pin(async {
            Ok(Some(crate::Memory {
                sources: vec![src("told")],
                detail: "Learned to swim.".into(),
            }))
        })
    }
}

#[test]
fn a_talk_reads_voices_and_memories_once_and_drops_what_is_forgotten_meanwhile() {
    let place = start(&["world"]);
    let seat = &place.1;
    let mut setting = life::setting();
    setting.owner = support::owner();
    setting.rules.turns = 4;
    let noon = At(life::at(0, 12, 0));
    let tick = life::record(
        1,
        "tick",
        noon.0,
        &ledger::Body::Tick(ledger::Tick {
            at: noon.0,
            verdicts: vec![],
            sights: vec![],
            encounters: vec![ledger::Encounter {
                place: "cafe".into(),
                agents: ["kite".into(), "reed".into()],
                why: ledger::Meaning::Unsettled,
                sought_by: None,
                joined: vec![],
            }],
        }),
    );
    let claimed = block(seat.claim(life_step("tick"), noon, 10, 3)).unwrap();
    let Claimed::Yours(claim) = claimed else {
        panic!("claim denied")
    };
    block(seat.commit(claim, vec![tick.proposal])).unwrap();

    let voices = Told::new(&[("reed", "Records tides."), ("kite", "Draws maps.")]);
    let memories = Arc::new(Counted(Mutex::default(), AtomicU64::new(0)));
    let living = Living::new(setting, Arc::new(seat.clone()))
        .unwrap()
        .with_voices(voices.clone() as Arc<dyn Voices>)
        .with_memories(memories.clone());
    let answer = |run: &Private| match run.label.as_str() {
        "world_turn" => json!({"say":"The water looks calm.","does":null,"offer":null,
            "answer":null,"mentions":[],"leaves":false}),
        "world_witness" => json!({"what":"Reed and Kite greeted each other."}),
        _ => json!({"spoke":"First names.","told":[],"heard":[],"matters":{"held":[],"new":[]}}),
    };
    let mut sent = vec![];
    // The opening and two of the four lines.
    for _ in 0..3 {
        assert!(step(seat, &living, noon, &answer, &mut sent));
    }
    assert!(
        sent.iter()
            .all(|run| run.input.contains("Learned to swim."))
    );
    place.withdraw("told");
    for _ in 0..3 {
        assert!(step(seat, &living, noon, &answer, &mut sent));
    }
    assert_eq!(sent.len(), 7);
    assert!(
        sent[2..]
            .iter()
            .all(|run| !run.input.contains("Learned to swim."))
    );
    assert!(sent[0].instructions.contains("-tone"));
    assert_eq!(voices.read.lock().unwrap().len(), 1);
    assert_eq!(*memories.0.lock().unwrap(), ["kite", "reed"]);
    assert!(voices.ended.lock().unwrap().is_empty());
    let _ = block(living.next(&support::owner(), noon)).unwrap();
    let _ = block(living.next(&support::owner(), noon)).unwrap();
    let ended = voices.ended.lock().unwrap();
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0].scene, voices.read.lock().unwrap()[0]);
    assert_eq!(ended[0].spoke.len(), 2);
    assert_eq!(
        (&*ended[0].spoke[0].from, &*ended[0].spoke[0].toward),
        ("kite", "reed")
    );
}

/// Says what the judge of a core would say about a talk, and counts how often it is asked.
struct Judge(Option<bool>, Arc<AtomicU64>);

impl Floor for Judge {
    fn reaction<'a>(
        &'a self,
        _: Opening<'a>,
    ) -> psys_outlets::BoxFuture<'a, Option<crate::life::group::Reaction>> {
        Box::pin(async { None })
    }
    fn settled<'a>(&'a self, talk: Talk<'a>) -> psys_outlets::BoxFuture<'a, Option<bool>> {
        assert!(!talk.evidence.contains(FEE), "what one member knows alone");
        assert!(!talk.sources.is_empty());
        self.1.fetch_add(1, Ordering::Relaxed);
        Box::pin(async { self.0 })
    }
}

#[test]
fn a_talk_ends_once_all_agree_and_goes_on_without_a_judge() {
    let turns = |sent: &[Private]| sent.iter().filter(|run| run.label == "space_turn").count();
    for (verdict, expected) in [(Some(true), 2), (Some(false), 6), (None, 6)] {
        let place = start(&["space/lab"]);
        let seat = &place.1;
        let asked = Arc::new(AtomicU64::new(0));
        let lab = space("lab", Reality::Hypothetical, Protocol::Turns { limit: 6 });
        let room = room(seat, lab, vec![matter("move")]);
        let room = room.with_floor(Arc::new(Judge(verdict, asked.clone())));
        let sent = drive(seat, &room, NOON, &reply);
        assert_eq!(turns(&sent), expected, "{verdict:?}");
        // What was said is compared with the evidence all the same, once.
        assert_eq!(sent.last().unwrap().label, "space_advice");
        assert_eq!(sent.len(), expected + 1);
        // Nobody is asked before both have spoken.
        let asked = asked.load(Ordering::Relaxed);
        assert_eq!(asked, if verdict == Some(true) { 1 } else { 4 });
        assert!(drive(seat, &room, NOON, &reply).is_empty());
    }
}
