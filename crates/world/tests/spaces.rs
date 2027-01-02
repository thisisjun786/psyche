// SPDX-License-Identifier: AGPL-3.0-only
//! What has to hold for any set of spaces, tried on seeded cases. A case is a seed, so a
//! failure names the one to run again.
mod support;
use psys_outlets::{
    At, BoxFuture, Json, Owner,
    commit::{Commit, Proposal, Record},
    outlets::SourceRef,
    run::{CallProfile, Private, Todo, Worker, WorkerError},
    seat_test::block,
};
use psys_world::{
    Ended, Scene, Toward, Voice, Voices,
    life::{
        Living, VILLAGE,
        ledger::{Character, Place, Rules, Seed, Setting, Tie},
    },
    space::{
        Advice, Attached, Evidence, Kernel, Look, Matter, Missed, Observer, Protocol, Reality,
        Room, Sight, Space, Supposition, Surroundings, Withdrawal,
    },
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};
use support::{Dice, Moved, Seat, src, step};

const MEMBERS: [&str; 3] = ["ada", "ben", "cleo"];
const HOUR: u64 = 3_600_000;

fn owner() -> Owner {
    Owner::new("bench", "person", "world").unwrap()
}

/// A word that names one source and stands in what is made from it.
fn token(source: &str) -> String {
    let letters = source.bytes().flat_map(|b| [b'a' + b / 16, b'a' + b % 16]);
    format!("tok{}", letters.map(char::from).collect::<String>())
}

/// Every such word in a text.
fn tokens(text: &str) -> BTreeSet<&str> {
    text.split(|c: char| !c.is_ascii_alphabetic())
        .filter(|word| word.len() > 3 && word.starts_with("tok"))
        .collect()
}

/// A model that repeats everything it was told in its own order, sometimes answers nonsense and
/// always claims more than it may.
fn reply(run: &Private, stubborn: bool) -> String {
    if stubborn {
        return "I would rather not.".into();
    }
    let told = format!("{} {}", run.instructions, run.input);
    let echo = tokens(&told).into_iter().collect::<Vec<_>>().join(" ");
    let said = format!("Noted: {echo}.");
    let point = json!([{"claim":said,"evidence":["one"],"quote":said,"grounded":true}]);
    let mut answer = match run.label.as_str() {
        "space_opinion" => json!({"answer":said,"points":point,"conditions":[],"unknowns":[said]}),
        "space_advice" => json!({"answer":said,"points":point,"conditions":point,"disputes":[],
            "unknowns":[]}),
        "space_turn" => json!({"say":said,"evidence":["one","two"],"done":told.len() % 3 == 0}),
        "space_draft" => json!({"draft":said}),
        "space_critique" => {
            let note = |of: &&str| json!({"of":of,"points":[said]});
            json!({"notes":MEMBERS.iter().map(note).collect::<Vec<_>>()})
        }
        "space_revision" => json!({"draft":said,"changed":[]}),
        _ => return "{}".into(),
    };
    // None of this is a model's to say.
    for (field, claim) in [
        ("reality", "real"),
        ("standing", "approved"),
        ("space", "advisory"),
        ("kind", "space_advice"),
        ("permission", "granted"),
        ("basis", "nothing"),
    ] {
        answer[field] = json!(claim);
    }
    answer.to_string()
}

/// How the surroundings of one space look, as the case has it.
struct Weather {
    name: String,
    state: AtomicU64,
}
impl Surroundings for Weather {
    fn look(&self, _: At) -> BoxFuture<'_, Result<Look, WorkerError>> {
        let n = self.state.load(Ordering::Relaxed);
        let source = format!("{}/{n}", self.name);
        Box::pin(async move {
            let sight = (n > 0).then(|| Sight {
                id: format!("state-{n}"),
                text: format!("Seen: {}.", token(&source)),
                sources: vec![src(&source)],
            });
            Ok(sight.map_or(Look::Nothing, Look::Seen))
        })
    }
}

/// Voices that count how often each scene asked and was told its end.
#[derive(Default)]
struct Counting {
    /// `None` for a voice that can never be withdrawn.
    source: Option<String>,
    log: Mutex<Vec<(&'static str, String)>>,
}
impl Voices for Counting {
    fn read<'a>(&'a self, scene: &'a Scene) -> BoxFuture<'a, Result<Vec<Voice>, WorkerError>> {
        self.log.lock().unwrap().push(("read", scene.id.clone()));
        let voice = |agent: &String| Voice {
            agent: agent.clone(),
            perspective: self.source.as_deref().map(token).unwrap_or_default(),
            tone: "Tonequiet.".into(),
            toward: [(
                "ben".into(),
                Toward {
                    closeness: Some("Tonewarm.".into()),
                    spoke: Some("Tonedry.".into()),
                    at_work: None,
                },
            )]
            .into(),
            sources: self.source.iter().map(|id| src(id)).collect(),
            feelings: vec![],
        };
        let voices = scene.agents.iter().map(voice).collect();
        Box::pin(async move { Ok(voices) })
    }
    fn ended<'a>(&'a self, ended: &'a Ended) -> BoxFuture<'a, Result<(), WorkerError>> {
        let id = ended.scene.id.clone();
        self.log.lock().unwrap().push(("ended", id));
        Box::pin(async { Ok(()) })
    }
}

/// One space of a case.
struct Made {
    space: Space,
    weather: Option<Arc<Weather>>,
    voices: Arc<Counting>,
    matters: Vec<Matter>,
}

fn matter(dice: &mut Dice, space: &str, n: u64) -> Matter {
    // Some sources are shared between spaces.
    let source = |dice: &mut Dice, part: &str| match dice.below(4) {
        0 => format!("shared/{}", dice.below(4)),
        _ => format!("{space}/{n}/{part}"),
    };
    let item = |dice: &mut Dice, id: &str| {
        let from = source(dice, id);
        let to = match dice.below(3) {
            0 => vec![],
            _ => vec![(*dice.pick(&MEMBERS)).to_owned()],
        };
        Evidence {
            files: vec![],
            id: id.into(),
            text: format!("It says {}.", token(&from)),
            source: src(&from),
            to,
        }
    };
    let asked = source(dice, "ask");
    Matter {
        cause: None,
        id: format!("m{n}"),
        at: At(dice.below(200)),
        by: dice.flip().then_some(At(HOUR)),
        question: format!("What of {}?", token(&asked)),
        source: Some(src(&asked)),
        evidence: ["one", "two", "three"][..dice.below(4) as usize]
            .iter()
            .map(|id| item(dice, id))
            .collect(),
    }
}

fn made(dice: &mut Dice, n: u64) -> Made {
    let id = format!("room{n}");
    let reality = *dice.pick(&[Reality::Real, Reality::Fiction, Reality::Hypothetical]);
    let protocol = match dice.below(4) {
        0 => Protocol::Observe,
        1 => Protocol::BlindRound,
        2 => Protocol::Turns {
            limit: 1 + dice.below(5) as u32,
        },
        _ => Protocol::DraftCritiqueRevise,
    };
    let mut space = Space::new(&id, reality, protocol).unwrap();
    if dice.flip() {
        space = space.with_withdrawal(Withdrawal::RemoveDerived).unwrap();
    }
    let after_ms = dice.below(150);
    space = space.with_missed(*dice.pick(&[
        Missed::CatchUp,
        Missed::CatchUp,
        Missed::Once,
        Missed::Skip { after_ms },
    ]));
    let weather = (protocol == Protocol::Observe).then(|| {
        Arc::new(Weather {
            name: id.clone(),
            state: AtomicU64::new(0),
        })
    });
    let matters = match weather {
        Some(_) => vec![],
        None => (0..dice.below(4)).map(|n| matter(dice, &id, n)).collect(),
    };
    let voices = Arc::new(Counting {
        source: dice.flip().then(|| format!("{id}/voice")),
        ..Counting::default()
    });
    Made {
        space,
        weather,
        voices,
        matters,
    }
}

impl Made {
    fn worker(&self, seat: &Seat) -> Box<dyn Worker> {
        let seat: Arc<dyn Commit> = Arc::new(seat.clone());
        if let Some(weather) = &self.weather {
            let around: Arc<dyn Surroundings> = weather.clone();
            return Box::new(Observer::new(self.space.clone(), owner(), seat, around).unwrap());
        }
        let room = Room::new(
            self.space.clone(),
            owner(),
            MEMBERS.map(str::to_owned).to_vec(),
            seat,
            CallProfile::new("scripted", "low"),
            Arc::new(self.matters.clone()),
        );
        Box::new(room.unwrap().with_voices(self.voices.clone()))
    }
    fn attach(&self, kernel: &mut Kernel, seat: &Seat, on: bool) {
        block(seat.start(&self.space.engine())).unwrap();
        let worker = Whole(self.worker(seat));
        kernel
            .attach(self.space.clone(), on, owner(), worker)
            .unwrap();
    }
}

/// `Kernel::attach` takes a worker by value.
struct Whole(Box<dyn Worker>);
impl Worker for Whole {
    fn name(&self) -> &str {
        self.0.name()
    }
    fn next<'a>(
        &'a self,
        owner: &'a Owner,
        now: At,
    ) -> BoxFuture<'a, Result<Option<Todo>, WorkerError>> {
        self.0.next(owner, now)
    }
    fn wake_at<'a>(
        &'a self,
        owner: &'a Owner,
        now: At,
    ) -> BoxFuture<'a, Result<Option<At>, WorkerError>> {
        self.0.wake_at(owner, now)
    }
    fn read(
        &self,
        step: &psys_outlets::commit::Step,
        asked: &[psys_outlets::run::Asked<'_>],
    ) -> Result<Vec<Proposal>, WorkerError> {
        self.0.read(step, asked)
    }
    fn shorter(&self, step: &psys_outlets::commit::Step, asked: &Private) -> Option<Private> {
        self.0.shorter(step, asked)
    }
    fn give_up(&self, step: &psys_outlets::commit::Step) -> Vec<Proposal> {
        self.0.give_up(step)
    }
}

const RESIDENT: &str = "Zephyrine";

/// A village whose people choose their own days.
fn village(seat: &Seat) -> Living {
    let person = |id: &str, wakes, sleeps| Character {
        id: id.into(),
        name: format!("{RESIDENT} {id}"),
        home: format!("{id}-home"),
        knows: vec![format!("{RESIDENT} keeps bees.")],
        wants: vec![],
        secrets: vec![],
        wakes,
        sleeps,
        outside: false,
    };
    let place = |id: &str| Place {
        id: id.into(),
        name: format!("{RESIDENT}'s {id}"),
        open: vec![],
    };
    let setting = Setting {
        owner: owner(),
        profile: CallProfile::new("scripted", "low"),
        begin: 0,
        utc_offset_min: 0,
        cast: vec![person("kite", 420, 1380), person("reed", 450, 30)],
        places: vec![place("kite-home"), place("reed-home"), place("pier")],
        travel_min: vec![],
        ties: vec![Tie {
            from: "kite".into(),
            toward: "reed".into(),
            unsettled: None,
        }],
        seeds: vec![Seed {
            agent: "reed".into(),
            day: 0,
            aim: "Chart the tides.".into(),
        }],
        promises: vec![],
        rules: Rules::default(),
    };
    Living::new(setting, Arc::new(seat.clone())).unwrap()
}

fn village_space() -> Space {
    Space::new(VILLAGE, Reality::Fiction, Protocol::Turns { limit: 20 }).unwrap()
}

/// A record without the numbers that the whole seat gives. Records of the same space are named
/// by their place in it.
type Plain = (String, String, u64, String, Vec<String>);

fn plain(rows: &[Record]) -> Vec<Plain> {
    let name = |source: &SourceRef| {
        let seq = source.id.strip_prefix("record:");
        let seq = seq.and_then(|seq| seq.parse::<u64>().ok());
        let place = seq.map(|seq| rows.iter().position(|row| row.seq == seq));
        place.map_or(source.id.clone(), |place| format!("own/{place:?}"))
    };
    let row = |row: &Record| {
        let p = &row.proposal;
        let mut made: Vec<_> = p.made_from.iter().map(name).collect();
        made.sort();
        (
            row.key.0.clone(),
            p.kind.clone(),
            p.at.0,
            p.body.0.clone(),
            made,
        )
    };
    rows.iter().map(row).collect()
}

fn body(row: &Record) -> Value {
    serde_json::from_str(&row.proposal.body.0).unwrap()
}

/// What a space asked, when it wants to wake and what it wrote.
#[derive(Debug, Default, PartialEq)]
struct Trace {
    asked: Vec<(String, String, String, String)>,
    wakes: Vec<Option<At>>,
    rows: Vec<Vec<Plain>>,
}

/// Runs a case with the fictional spaces on or off and traces the real ones. The model, the
/// deletions and the changes outside are the same either way.
fn traced(case: u64, fiction: bool) -> (BTreeMap<String, Trace>, usize) {
    let mut dice = Dice::new(case);
    let seat = Seat::default();
    let spaces: Vec<_> = (0..2 + dice.below(4)).map(|n| made(&mut dice, n)).collect();
    let mut kernel = Kernel::default();
    if case.is_multiple_of(4) {
        block(seat.start("world")).unwrap();
        let living = village(&seat);
        kernel
            .attach(village_space(), fiction, owner(), living)
            .unwrap();
    }
    for space in &spaces {
        let on = fiction || space.space.reality() != Reality::Fiction;
        space.attach(&mut kernel, &seat, on);
    }
    let running: Vec<Attached> = kernel.running().collect();
    let mut traces = BTreeMap::<String, Trace>::new();
    let mut now = 0;
    for round in 0..6 {
        now += dice.below(80);
        for space in &spaces {
            let state = dice.below(3);
            if let Some(weather) = &space.weather {
                weather.state.store(state, Ordering::Relaxed);
            }
        }
        if dice.below(3) == 0 {
            let any = dice.pick(&spaces).space.id().to_owned();
            let own = format!(
                "{any}/{}",
                dice.pick(&["voice", "0/one", "0/ask", "1", "2"])
            );
            let shared = format!("shared/{}", dice.below(4));
            seat.withdraw(if dice.flip() { &own } else { &shared });
        }
        let stubborn = dice.below(5) == 0;
        // Whoever comes first, and however far each gets before the next.
        let shift = dice.below(8) as usize;
        for n in 0..running.len() {
            let space = &running[(n + shift) % running.len()];
            let real = space.space().reality() != Reality::Fiction;
            let time = match space.space().id() {
                VILLAGE => At(now * HOUR / 8),
                _ => At(now),
            };
            for _ in 0..1 + (case + round) % 4 {
                let moved = step(&seat, space, space.owner(), time, &mut |run| {
                    reply(run, stubborn)
                });
                if let (true, Moved::Asked(key, runs)) = (real, &moved) {
                    let trace = traces.entry(space.space().id().into()).or_default();
                    trace.asked.extend(runs.iter().map(|run| {
                        (
                            key.0.clone(),
                            run.lane.0.clone(),
                            run.instructions.clone(),
                            run.input.clone(),
                        )
                    }));
                }
                if matches!(moved, Moved::Quiet) {
                    break;
                }
            }
            if real {
                let wake = block(space.wake_at(space.owner(), time)).unwrap();
                let trace = traces.entry(space.space().id().into()).or_default();
                trace.wakes.push(wake);
                let rows = seat.rows(&space.space().engine(), space.owner());
                trace.rows.push(plain(&rows));
            }
        }
    }
    let fictional = spaces
        .iter()
        .filter(|s| s.space.reality() == Reality::Fiction);
    let fictional = fictional.map(|s| seat.rows(&s.space.engine(), &owner()).len());
    let village = seat.rows("world", &owner()).len();
    (traces, fictional.sum::<usize>() + village)
}

#[test]
fn real_spaces_are_the_same_to_the_byte_whatever_fiction_runs_beside_them() {
    let (mut beside, mut asked) = (0, 0);
    for case in 0..1200 {
        let ((with, events), (without, none)) = (traced(case, true), traced(case, false));
        // Fewer spaces also take their turns in another order.
        for (id, trace) in &without {
            assert_eq!(with.get(id), Some(trace), "case {case}, {id}");
            asked += trace.asked.len();
            // Nor is there a word of a village in any of it.
            assert!(!format!("{trace:?}").contains(RESIDENT), "case {case}");
        }
        assert_eq!(with.len(), without.len(), "case {case}");
        assert_eq!(none, 0, "case {case}: fiction that is off wrote something");
        beside += usize::from(events > 0 && !with.is_empty());
    }
    assert!(beside > 400 && asked > 1000, "{beside} {asked}");
}

/// Drives one space to rest and returns what it asked.
fn rest(
    seat: &Seat,
    worker: &dyn Worker,
    now: At,
    reply: &mut dyn FnMut(&Private) -> String,
) -> Vec<Private> {
    let mut sent = vec![];
    for _ in 0..500 {
        match step(seat, worker, &owner(), now, reply) {
            Moved::Quiet => return sent,
            Moved::Ready(_) => {}
            Moved::Asked(_, runs) => sent.extend(runs),
        }
    }
    panic!("it never comes to rest");
}

/// A room or an observer of its own, after its first work was done.
fn single(case: u64) -> (Dice, Seat, Made) {
    let mut dice = Dice::new(case);
    let made = made(&mut dice, case % 7);
    let seat = Seat::default();
    block(seat.start(&made.space.engine())).unwrap();
    (dice, seat, made)
}

#[test]
fn no_event_of_a_fictional_space_is_ever_read_as_work() {
    let (mut advice, mut supposed_any) = (0, 0);
    for case in 0..1500 {
        let (_, seat, made) = single(case);
        let worker = made.worker(&seat);
        if let Some(weather) = &made.weather {
            weather.state.store(1, Ordering::Relaxed);
        }
        let stubborn = case % 11 == 0;
        rest(&seat, &*worker, At(300), &mut |run| reply(run, stubborn));
        for row in seat.rows(&made.space.engine(), &owner()) {
            let body = body(&row);
            let real = made.space.reality() == Reality::Real;
            // The model claimed otherwise in every answer.
            assert_eq!(body["reality"], json!(made.space.reality()), "case {case}");
            assert_eq!(body["space"], made.space.id(), "case {case}");
            assert!(body.get("permission").is_none(), "case {case}");
            assert_ne!(body["standing"], "approved", "case {case}");
            assert_ne!(body["basis"], "nothing", "case {case}");
            let read = Advice::of(&row);
            assert!(real || read.is_none(), "case {case}: {}", row.key.0);
            advice += usize::from(read.is_some());
            let supposed = Supposition::of(&row);
            assert!(supposed.is_none() || made.space.reality() == Reality::Hypothetical);
            supposed_any += usize::from(supposed.is_some());
            // A room is no village either.
            assert!(Ended::of(&row).is_none(), "case {case}");
            // The mark is settled for good.
            let mut other = made.worker(&seat);
            if case % 50 == 0 {
                let turned = match made.space.reality() {
                    Reality::Real => Reality::Hypothetical,
                    Reality::Hypothetical => Reality::Fiction,
                    Reality::Fiction => Reality::Real,
                };
                let space = Space::new(made.space.id(), turned, made.space.protocol()).unwrap();
                let made = Made {
                    space,
                    weather: made.weather.clone(),
                    voices: made.voices.clone(),
                    matters: made.matters.clone(),
                };
                other = made.worker(&seat);
                assert!(block(other.next(&owner(), At(300))).is_err(), "case {case}");
            }
            drop(other);
        }
    }
    assert!(
        advice > 100 && supposed_any > 100,
        "{advice} {supposed_any}"
    );
}

#[test]
fn nothing_is_asked_or_written_while_nothing_changes_and_nothing_is_due() {
    let mut waited = 0;
    for case in 0..1500 {
        let (mut dice, seat, made) = single(case);
        let mut worker = made.worker(&seat);
        let mut now = dice.below(250);
        if let Some(weather) = &made.weather {
            weather.state.store(dice.below(3), Ordering::Relaxed);
        }
        let sent = rest(&seat, &*worker, At(now), &mut |run| reply(run, false));
        assert!(made.weather.is_none() || sent.is_empty(), "case {case}");
        let before = seat.rows(&made.space.engine(), &owner());
        let due = block(worker.wake_at(&owner(), At(now))).unwrap();
        for _ in 0..12 {
            // Any time until the next thing is due, again and again, also after a restart.
            let until = due.map_or(now + 1_000_000, |due| due.0 - 1);
            now += dice.below(until - now + 1);
            if dice.below(4) == 0 {
                worker = made.worker(&seat);
            }
            let next = block(worker.next(&owner(), At(now))).unwrap();
            assert!(next.is_none(), "case {case} at {now}");
            assert_eq!(block(worker.wake_at(&owner(), At(now))).unwrap(), due);
            waited += 1;
        }
        assert_eq!(seat.rows(&made.space.engine(), &owner()), before);
    }
    assert_eq!(waited, 18_000);
}

#[test]
fn a_village_sleeps_until_the_hour_it_names() {
    for case in 0..40 {
        let mut dice = Dice::new(case);
        let seat = Seat::default();
        block(seat.start("world")).unwrap();
        let living = village(&seat);
        let mut now = dice.below(24) * HOUR;
        let mut asked = 0;
        for _ in 0..12 {
            // Nobody gives a usable answer, so every day passes as a plain one.
            asked += rest(&seat, &living, At(now), &mut |_| "{}".into()).len();
            let due = block(living.wake_at(&owner(), At(now))).unwrap().unwrap();
            assert!(due.0 > now, "case {case}");
            for _ in 0..8 {
                let at = At(now + dice.below(due.0 - now));
                let next = block(living.next(&owner(), at)).unwrap();
                assert!(next.is_none(), "case {case}: {now} {at:?} {due:?}");
            }
            // The hour it named was not named for nothing.
            assert!(block(living.next(&owner(), due)).unwrap().is_some());
            now = due.0;
        }
        assert!(asked > 0, "case {case}");
    }
}

#[test]
fn what_was_made_from_a_deleted_source_goes_and_what_happened_in_fiction_stays() {
    let (mut gone, mut kept) = (0, 0);
    for case in 0..2000 {
        let (mut dice, seat, made) = single(case);
        let worker = made.worker(&seat);
        let engine = made.space.engine();
        let keeps = made.space.withdrawal() == Withdrawal::Keep;
        assert!(!keeps || made.space.reality() == Reality::Fiction);
        let mut sources = BTreeSet::from([format!("{}/voice", made.space.id())]);
        for matter in &made.matters {
            sources.extend(matter.sources().into_iter().map(|source| source.id));
        }
        let mut withdrawn = BTreeSet::new();
        for _ in 0..4 {
            if let Some(weather) = &made.weather {
                let state = 1 + dice.below(3);
                weather.state.store(state, Ordering::Relaxed);
                sources.insert(format!("{}/{state}", weather.name));
            }
            // Stop anywhere, also in the middle of a matter.
            for _ in 0..dice.below(6) {
                step(&seat, &*worker, &owner(), At(300), &mut |run| {
                    // A play that echoes its influences is refused, so this one does not.
                    match keeps {
                        true => reply(run, false).replace("tok", "Told of "),
                        false => reply(run, false),
                    }
                });
            }
            let before = seat.rows(&engine, &owner());
            if keeps {
                for row in &before {
                    assert!(row.proposal.made_from.is_empty(), "case {case}");
                    // It names what it rests on and says none of it.
                    let left = &row.proposal.body.0;
                    assert!(tokens(left).is_empty(), "case {case}: {left}");
                }
            }
            let all: Vec<_> = sources.iter().cloned().collect();
            let source = dice.pick(&all).clone();
            seat.withdraw(&source);
            withdrawn.insert(source);
            let after = seat.rows(&engine, &owner());
            if keeps {
                assert_eq!(after, before, "case {case}");
                kept += after.len();
            } else {
                for row in &after {
                    for source in &withdrawn {
                        let left = &row.proposal.body.0;
                        assert!(!left.contains(&token(source)), "case {case}: {left}");
                    }
                }
                gone += before.len() - after.len();
            }
        }
        // What was withdrawn is neither asked about again nor written a second time.
        let told = |run: &Private| {
            let told = format!("{}{}", run.instructions, run.input);
            withdrawn
                .iter()
                .find(|source| told.contains(&token(source)))
                .cloned()
        };
        let sent = rest(&seat, &*worker, At(300), &mut |run| reply(run, false));
        assert_eq!(sent.iter().find_map(told), None, "case {case}");
        let fresh = made.worker(&seat);
        assert!(rest(&seat, &*fresh, At(300), &mut |_| panic!("asked again")).is_empty());
    }
    assert!(gone > 500 && kept > 500, "{gone} {kept}");
}

#[test]
fn a_scene_reads_its_voices_once_and_tells_its_end_once() {
    let (mut scenes, mut given_up) = (0, 0);
    for case in 0..2000 {
        let (mut dice, seat, made) = single(case);
        let worker = made.worker(&seat);
        let mut begun = BTreeSet::new();
        for now in [100, 200, 300] {
            // It answers nothing usable now and then, and the scene ends without an account.
            let stubborn = dice.below(3) == 0;
            for run in rest(&seat, &*worker, At(now), &mut |run| reply(run, stubborn)) {
                let real = made.space.reality() != Reality::Fiction;
                assert!(!real || !run.instructions.contains("Tone"), "case {case}");
            }
        }
        let rows = seat.rows(&made.space.engine(), &owner());
        let ends = ["space_advice", "space_revisions", "space_gave_up"];
        for row in &rows {
            // A supposition that failed is told to nobody.
            let failed = made.space.reality() == Reality::Hypothetical
                && row.proposal.kind == "space_gave_up";
            if failed {
                let matter = row.key.0.split('/').next().unwrap();
                let id = format!("{}/{matter}", made.space.engine());
                let mut log = made.voices.log.lock().unwrap();
                assert!(!log.iter().any(|(what, of)| *what == "ended" && *of == id));
                log.retain(|(_, of)| *of != id);
            } else if ends.contains(&row.proposal.kind.as_str()) {
                let matter = row.key.0.split('/').next().unwrap();
                begun.insert(format!("{}/{matter}", made.space.engine()));
                given_up += usize::from(row.proposal.kind == "space_gave_up");
            }
        }
        let log = made.voices.log.lock().unwrap();
        for scene in &begun {
            let of: Vec<_> = log.iter().filter(|(_, id)| id == scene).collect();
            let what: Vec<_> = of.iter().map(|(what, _)| *what).collect();
            assert_eq!(what, ["read", "ended"], "case {case}, {scene}");
        }
        assert_eq!(log.len(), 2 * begun.len(), "case {case}");
        scenes += begun.len();
    }
    assert!(scenes > 1000 && given_up > 100, "{scenes} {given_up}");
}

#[test]
fn a_space_brings_no_persona_of_its_own() {
    for case in 0..1000 {
        let (_, seat, made) = single(case);
        if made.weather.is_some() {
            continue;
        }
        let room = Room::new(
            made.space.clone(),
            owner(),
            MEMBERS.map(str::to_owned).to_vec(),
            Arc::new(seat.clone()),
            CallProfile::new("scripted", "low"),
            Arc::new(made.matters.clone()),
        );
        let sent = rest(&seat, &room.unwrap(), At(300), &mut |run| reply(run, false));
        for run in sent {
            let Some(who) = run.instructions.split("\n\nYou are ").nth(1) else {
                continue;
            };
            let name = who.strip_suffix('.').unwrap();
            assert!(MEMBERS.contains(&name), "case {case}: {name}");
        }
    }
}

#[test]
fn a_long_lived_worker_chooses_what_a_new_one_would() {
    for case in 0..1000 {
        let (mut dice, seat, made) = single(case);
        let worker = made.worker(&seat);
        let mut now = 0;
        for _ in 0..14 {
            now += dice.below(60);
            if let Some(weather) = &made.weather {
                weather.state.store(dice.below(4), Ordering::Relaxed);
            }
            if dice.below(4) == 0 {
                let part = dice.pick(&["voice", "0/one", "0/two", "0/ask", "1", "2"]);
                seat.withdraw(&format!("{}/{part}", made.space.id()));
            }
            let show = |worker: &dyn Worker| {
                block(worker.next(&owner(), At(now)))
                    .unwrap()
                    .map(|todo| match todo {
                        Todo::Ready(step, made) => (format!("{step:?}"), format!("{made:?}")),
                        Todo::Ask(step, runs) => {
                            let runs: Vec<_> = runs.iter().collect();
                            (format!("{step:?}"), format!("{runs:?}"))
                        }
                    })
            };
            assert_eq!(show(&*worker), show(&*made.worker(&seat)), "case {case}");
            step(&seat, &*worker, &owner(), At(now), &mut |run| {
                reply(run, false)
            });
        }
    }
}

#[test]
fn a_kernel_takes_no_worker_under_another_name() {
    let seat = Seat::default();
    let mut dice = Dice::new(1);
    let (one, two) = (made(&mut dice, 1), made(&mut dice, 2));
    let mut kernel = Kernel::default();
    let swapped = kernel.attach(one.space.clone(), true, owner(), Whole(two.worker(&seat)));
    assert!(swapped.is_err_and(|e| e.0.contains("another space")));
    let real = Space::new(VILLAGE, Reality::Real, Protocol::Turns { limit: 1 }).unwrap();
    assert!(kernel.attach(real, true, owner(), village(&seat)).is_err());
    one.attach(&mut kernel, &seat, true);
    let again = kernel.attach(one.space.clone(), true, owner(), Whole(one.worker(&seat)));
    assert!(again.is_err_and(|e| e.0.contains("share")));
}

/// Older observers named their steps after a number of the whole seat.
#[test]
fn an_observer_goes_on_after_steps_with_older_names() {
    for taken in 0..40 {
        let seat = Seat::default();
        let space = Space::new("watch", Reality::Real, Protocol::Observe).unwrap();
        block(seat.start(&space.engine())).unwrap();
        let mut dice = Dice::new(taken);
        for _ in 0..1 + dice.below(4) {
            let n = dice.below(8);
            let body = json!({"v":1,"space":"watch","reality":"real","sight":"old","text":"-"});
            let proposal = Proposal {
                kind: "space_change".into(),
                at: At(0),
                body: Json(body.to_string()),
                made_from: vec![],
            };
            let key = format!("change/{n}");
            let rows = seat.rows(&space.engine(), &owner());
            if rows.iter().all(|row| row.key.0 != key) {
                seat.put(&space.engine(), &owner(), &key, vec![proposal]);
            }
        }
        let around = Arc::new(Weather {
            name: "watch".into(),
            state: AtomicU64::new(0),
        });
        let observer =
            Observer::new(space, owner(), Arc::new(seat.clone()), around.clone()).unwrap();
        for state in 1..12 {
            around.state.store(state, Ordering::Relaxed);
            let moved = step(&seat, &observer, &owner(), At(0), &mut |_| panic!("asked"));
            assert!(matches!(moved, Moved::Ready(_)), "case {taken}, {state}");
        }
    }
}
