// SPDX-License-Identifier: AGPL-3.0-only
//! How long a wake takes when a core runs many spaces with a long past. Nothing here asks a
//! model, and the seat is in memory, so the time is that of the engine:
//! `cargo test --release -p psys-world --test speed -- --ignored --nocapture`
mod support;
use psys_outlets::{
    At, BoxFuture, Json, Owner,
    commit::Proposal,
    outlets::SourceRef,
    run::{CallProfile, Worker, WorkerError},
    seat_test::block,
};
use psys_world::{
    Activity, Day, Participant, Schedule, World,
    life::{
        Living,
        ledger::{Body, Character, In, Place, Rules, Setting, VERSION},
    },
    space::{
        Attached, Evidence, Kernel, Matter, Observer, Protocol, Reality, Room, Sight, Space,
        Surroundings,
        board::{Board, Materials, Original, Versions},
    },
};
use serde_json::json;
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};
use support::{Dice, Moved, Seat, src, step};

const NOW: At = At(1_000_000);

fn owner() -> Owner {
    Owner::new("bench", "person", "world").unwrap()
}

struct Weather(AtomicU64);
impl Surroundings for Weather {
    fn look(&self, _: At) -> BoxFuture<'_, Result<Option<Sight>, WorkerError>> {
        let n = self.0.load(Ordering::Relaxed);
        Box::pin(async move {
            Ok(Some(Sight {
                id: format!("state-{n}"),
                text: format!("The water stands at {n} centimetres."),
                sources: vec![src(&format!("gauge/{n}"))],
            }))
        })
    }
}

fn observers(seat: &Seat, spaces: u64, changes: u64) -> (Vec<Attached>, Vec<Arc<Weather>>) {
    let mut kernel = Kernel::default();
    let mut weather = vec![];
    for n in 0..spaces {
        let reality = [Reality::Real, Reality::Fiction][(n % 2) as usize];
        let space = Space::new(&format!("watch-{n}"), reality, Protocol::Observe).unwrap();
        block(psys_outlets::commit::Commit::start(seat, &space.engine())).unwrap();
        let around = Arc::new(Weather(AtomicU64::new(0)));
        let seen: Arc<dyn Surroundings> = around.clone();
        let observer = Observer::new(space.clone(), owner(), Arc::new(seat.clone()), seen).unwrap();
        for change in 1..=changes {
            around.0.store(n * 100_000 + change, Ordering::Relaxed);
            assert!(matches!(take(seat, &observer), Moved::Ready(_)));
        }
        kernel.attach(space, true, owner(), observer).unwrap();
        weather.push(around);
    }
    (kernel.running().collect(), weather)
}

fn take(seat: &Seat, worker: &dyn Worker) -> Moved {
    step(seat, worker, &owner(), NOW, &mut |_| {
        panic!("asked a model")
    })
}

/// Runs `round` until it is warm and then `rounds` times, and prints the time of one wake.
fn time(name: &str, rounds: u32, wakes: u32, seat: &Seat, mut round: impl FnMut()) {
    round();
    seat.reads();
    let start = Instant::now();
    for _ in 0..rounds {
        round();
    }
    let one = start.elapsed().as_nanos() / u128::from(rounds * wakes);
    let reads = seat.reads() / u64::from(rounds * wakes);
    println!("{}", json!({"case":name,"ns":one,"seat_reads":reads}));
}

fn quiet(_: &Seat, worker: &dyn Worker) {
    let next = block(worker.next(&owner(), NOW)).unwrap();
    assert!(next.is_none(), "something was due");
}

fn matter(n: u64) -> Matter {
    let evidence = |id: &str, to: &str| Evidence {
        id: id.into(),
        source: src(&format!("file/{n}/{id}")),
        text: format!("The {id} of case {n} names a fee of {n} euros."),
        to: vec![to.into()],
    };
    Matter {
        id: format!("matter-{n}"),
        at: At(n),
        by: None,
        question: format!("Do we settle case {n}?"),
        source: Some(src(&format!("ask/{n}"))),
        evidence: vec![evidence("contract", "ada"), evidence("letter", "ben")],
    }
}

fn answer(run: &psys_outlets::run::Private) -> String {
    let _ = run;
    json!({"answer":"Settle it.","points":[],"conditions":[],"disputes":[],"unknowns":[]})
        .to_string()
}

fn room(seat: &Seat, matters: Vec<Matter>) -> Room {
    let space = Space::new("advisory", Reality::Real, Protocol::BlindRound).unwrap();
    Room::new(
        space,
        owner(),
        vec!["ada".into(), "ben".into()],
        Arc::new(seat.clone()),
        CallProfile::new("scripted", "low"),
        Arc::new(matters),
    )
    .unwrap()
}

fn village(seat: &Seat, events: u64) -> Living {
    let person = |id: &str| Character {
        id: id.into(),
        name: id.into(),
        home: "home".into(),
        knows: vec![],
        wants: vec![],
        secrets: vec![],
        wakes: 420,
        sleeps: 1380,
        // Nobody has a day of their own, so nothing is ever due.
        outside: true,
    };
    let setting = Setting {
        owner: owner(),
        profile: CallProfile::new("scripted", "low"),
        begin: 0,
        utc_offset_min: 0,
        cast: vec![person("kite"), person("reed")],
        places: vec![Place {
            id: "home".into(),
            name: "home".into(),
            open: vec![],
        }],
        travel_min: vec![],
        ties: vec![],
        seeds: vec![],
        promises: vec![],
        rules: Rules::default(),
    };
    for n in 0..events {
        let letter = SourceRef {
            id: format!("letter/{n}"),
            revision: 1,
        };
        let body = Body::In(In {
            source: letter.id.clone(),
            revision: 1,
            author: "visitor".into(),
            to: vec!["kite".into()],
            text: format!("The ferry of day {n} was late again."),
            at: n,
        });
        let mut body = serde_json::to_value(body).unwrap();
        body["v"] = json!(VERSION);
        let proposal = Proposal {
            kind: "life_in".into(),
            at: At(n),
            body: Json(body.to_string()),
            made_from: vec![letter],
        };
        seat.put(
            "world",
            &owner(),
            &format!("in/letter/{n}@1"),
            vec![proposal],
        );
    }
    Living::new(setting, Arc::new(seat.clone())).unwrap()
}

fn plan(seat: &Seat, days: u64) -> World {
    let day = |n: u64| {
        Activity::Journal(Day {
            name: format!("d{n}"),
            agent: Participant {
                agent_id: "reed".into(),
                place: "home".into(),
                free: true,
            },
            slots: vec![],
            close: At(n + 1),
            observations: vec![],
            basis: vec![],
        })
    };
    for n in 0..days {
        let entry = json!({"post":null,"cause":"day","summary":"A quiet day.","detail":"Rain."});
        let proposal = Proposal {
            kind: "world_day_close".into(),
            at: At(n + 1),
            body: Json(entry.to_string()),
            made_from: vec![],
        };
        let key = format!("day/reed/named/d{n}/close");
        seat.put("world", &owner(), &key, vec![proposal]);
    }
    let schedule = Schedule::new(owner(), (0..days).map(day).collect()).unwrap();
    World::new(schedule, Arc::new(seat.clone()), "scripted".into())
}

/// A folder of documents with nothing to see but their versions.
struct Folder(Mutex<Versions>);
impl Materials for Folder {
    fn versions(&self, _: At) -> BoxFuture<'_, Result<Option<Versions>, WorkerError>> {
        let all = self.0.lock().unwrap().clone();
        Box::pin(std::future::ready(Ok(Some(all))))
    }
    fn open<'a>(
        &'a self,
        id: &'a str,
        version: &'a str,
    ) -> BoxFuture<'a, Result<Option<Original>, WorkerError>> {
        let original = Original {
            address: format!("docs/{id}.md"),
            title: id.into(),
            text: format!("{id} says {version}. The fee is due in May."),
            at: NOW,
        };
        Box::pin(std::future::ready(Ok(Some(original))))
    }
}

/// A board on which every document changed once and was read.
fn board(seat: &Seat, documents: u64) -> (Board, Arc<Folder>) {
    let id = |n: u64| format!("doc-{n}");
    let space = Space::new("lab", Reality::Real, Protocol::Observe).unwrap();
    let all = (0..documents).map(|n| (id(n), "v0".into())).collect();
    let folder = Arc::new(Folder(Mutex::new(all)));
    let still = Arc::new(Weather(AtomicU64::new(0)));
    let shared = Arc::new(seat.clone());
    let watch = Observer::new(space.clone(), owner(), shared.clone(), still).unwrap();
    let profile = CallProfile::new("scripted", "low");
    let board = Board::new(space, owner(), shared, watch, folder.clone(), profile).unwrap();
    let board = board.with_per_day(usize::MAX);
    settle(seat, &board);
    for n in 0..documents {
        folder.0.lock().unwrap().insert(id(n), "v1".into());
    }
    settle(seat, &board);
    (board, folder)
}

fn settle(seat: &Seat, board: &Board) -> u32 {
    let quote = "The fee is due in May.";
    let grasp = json!({"topic":"Fees","gist":"When the fee is due.","research":null,
        "facts":[{"quote":quote,"replaces":null}]})
    .to_string();
    let mut steps = 0;
    while !matches!(
        step(seat, board, &owner(), NOW, &mut |_| grasp.clone()),
        Moved::Quiet
    ) {
        steps += 1;
    }
    steps
}

fn started(engines: &[&str]) -> Seat {
    let seat = Seat::default();
    for engine in engines {
        block(psys_outlets::commit::Commit::start(&seat, engine)).unwrap();
    }
    seat
}

#[test]
#[ignore = "a measurement"]
fn a_wake_with_a_long_past() {
    for (spaces, changes) in [(100, 50), (500, 10), (500, 100), (1, 5000)] {
        let seat = Seat::default();
        let (all, weather) = observers(&seat, spaces, changes);
        let events = spaces * changes;
        let rounds = if spaces == 1 { 200 } else { 10 };
        let name = format!("observe_quiet/{spaces}x{changes}");
        time(&name, rounds, spaces as u32, &seat, || {
            all.iter().for_each(|space| quiet(&seat, space));
        });
        // Something is deleted that one of the others had seen.
        let mut dice = Dice::new(events);
        let mut round = 0;
        let name = format!("observe_after_a_deletion_elsewhere/{spaces}x{changes}");
        time(&name, rounds, spaces as u32, &seat, || {
            round += 1;
            seat.withdraw(&format!("elsewhere/{round}/{}", dice.below(9)));
            all.iter().for_each(|space| quiet(&seat, space));
        });
        let name = format!("observe_change/{spaces}x{changes}");
        time(&name, rounds, spaces as u32, &seat, || {
            for (space, around) in all.iter().zip(&weather) {
                around.0.fetch_add(1, Ordering::Relaxed);
                assert!(matches!(take(&seat, space), Moved::Ready(_)));
            }
        });
    }

    for documents in [500, 2000] {
        let seat = started(&["space/lab"]);
        let start = Instant::now();
        let (board, folder) = board(&seat, documents);
        let ms = start.elapsed().as_millis();
        println!(
            "{}",
            json!({"case":format!("board_all_changed/{documents}"),"ms":ms})
        );
        time(&format!("board_quiet/{documents}"), 100, 1, &seat, || {
            quiet(&seat, &board);
        });
        let mut round = 1;
        let name = format!("board_change/{documents}");
        time(&name, 20, 1, &seat, || {
            round += 1;
            let version = format!("v{round}");
            folder.0.lock().unwrap().insert("doc-7".into(), version);
            assert_eq!(settle(&seat, &board), 2);
        });
    }

    let seat = started(&["space/advisory"]);
    let advisory = room(&seat, (0..500).map(matter).collect());
    let start = Instant::now();
    let mut steps = 0_u32;
    while !matches!(
        step(&seat, &advisory, &owner(), NOW, &mut answer),
        Moved::Quiet
    ) {
        steps += 1;
    }
    let one = start.elapsed().as_nanos() / u128::from(steps);
    println!(
        "{}",
        json!({"case":"room_step/500_matters","ns":one,"steps":steps})
    );
    time("room_quiet/500_matters", 20, 1, &seat, || {
        quiet(&seat, &advisory);
    });

    let seat = started(&["world"]);
    let living = village(&seat, 5000);
    time("village_quiet/5000", 50, 1, &seat, || quiet(&seat, &living));

    let seat = started(&["world"]);
    let world = plan(&seat, 5000);
    time("planned_quiet/5000", 50, 1, &seat, || quiet(&seat, &world));
}
