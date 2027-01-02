// SPDX-License-Identifier: AGPL-3.0-only
//! The rebuilt views of random ledgers, against a plain store and against the
//! rules that hold for every ledger. A failure names its seed.
use psys_outlets::{
    At, BoxFuture, Owner,
    canon::{
        Band, Closeness, Decay, Ending, Event, Feeling, Mood, Reality, Shade, SpaceEnded,
        SpaceOpened, Withdrawal, admit,
    },
    commit::{Proposal, Record, RecordReader, Refusal, Step, StepKey, Unsure},
    outlets::SourceRef,
    projection::{
        Batch, Mark, MemoryProjection, ProjectionStore, Section, events, rules, space, sync,
    },
    projection_test::{
        oracle::{Naive, Random, foreign, record},
        stream,
    },
    seat_test::block,
    stream::{EngineId, Scope, StreamKind},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

const SECTIONS: [Section; 8] = [
    Section::Rules,
    Section::Levels,
    Section::Address,
    Section::Contacts,
    Section::Persona,
    Section::Setting,
    Section::Space,
    Section::Events,
];

fn owner() -> Owner {
    stream(Scope::Conversation { agent: "mara" })
}

/// Every row as text, so that the order of JSON keys counts too.
fn rows(store: &dyn ProjectionStore) -> Vec<(Section, String, String)> {
    rows_of(store, &owner())
}

fn rows_of(store: &dyn ProjectionStore, owner: &Owner) -> Vec<(Section, String, String)> {
    let mut all = Vec::new();
    for section in SECTIONS {
        let own = block(store.rows(owner, section)).unwrap();
        all.extend(
            own.into_iter()
                .map(|(key, row)| (section, key, row.to_string())),
        );
    }
    all
}

/// A seat that only reads. Records fall with what they were made from.
#[derive(Default)]
struct Desk {
    records: Mutex<Vec<Record>>,
    fallen: Mutex<Vec<SourceRef>>,
}

impl Desk {
    fn withdraw(&self, id: &str) {
        let mut fallen = self.fallen.lock().unwrap();
        let mut waiting = vec![id.to_owned()];
        while let Some(id) = waiting.pop() {
            if fallen.iter().any(|source| source.id == id) {
                continue;
            }
            for record in self.records.lock().unwrap().iter() {
                if record.proposal.made_from.iter().any(|from| from.id == id) {
                    waiting.push(format!("record:{}", record.seq));
                }
            }
            fallen.push(SourceRef { id, revision: 1 });
        }
    }

    fn standing(&self) -> Vec<Record> {
        let fallen = self.fallen.lock().unwrap();
        let gone: BTreeSet<_> = fallen.iter().map(|source| source.id.as_str()).collect();
        let records = self.records.lock().unwrap();
        let stands = |record: &&Record| !gone.contains(format!("record:{}", record.seq).as_str());
        records.iter().filter(stands).cloned().collect()
    }
}

impl RecordReader for Desk {
    fn read<'a>(
        &'a self,
        engine: &'a str,
        owner: &'a Owner,
        after: u64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<Record>, Unsure>> {
        Box::pin(async move {
            let own = |r: &Record| r.seq > after && r.engine == engine && r.owner == *owner;
            let rows = self.standing().into_iter().filter(own);
            Ok(rows.take(limit).collect())
        })
    }
    fn done<'a>(
        &'a self,
        _: &'a str,
        _: &'a Owner,
        _: u64,
        _: usize,
    ) -> BoxFuture<'a, Result<Vec<(u64, StepKey)>, Unsure>> {
        unreachable!("a view asks for no steps")
    }
    fn fallen<'a>(&'a self, _: &'a [SourceRef]) -> BoxFuture<'a, Result<Vec<SourceRef>, Unsure>> {
        unreachable!("a view reads withdrawals in order")
    }
    fn fallen_since(
        &self,
        after: u64,
        limit: usize,
    ) -> BoxFuture<'_, Result<Vec<(u64, SourceRef)>, Unsure>> {
        Box::pin(async move {
            let fallen = self.fallen.lock().unwrap();
            let rows = (1..).zip(fallen.iter().cloned());
            Ok(rows.filter(|(n, _)| *n > after).take(limit).collect())
        })
    }
}

#[test]
fn any_ledger_any_clock_and_any_withdrawals_end_at_the_rows_of_the_plain_store() {
    let source = |id: String| SourceRef { id, revision: 1 };
    for seed in 0..2_000 {
        let mut random = Random(seed);
        let scope = random.pick(&[
            Scope::Conversation { agent: "mara" },
            Scope::Conversation { agent: "mara" },
            Scope::Project { project: "harbor" },
            Scope::Relation {
                observer: "mara",
                target: "rin",
            },
            Scope::Contact,
            Scope::Space { space: "village" },
            Scope::Space { space: "room" },
        ]);
        let owner = stream(scope);
        let engine = match scope {
            Scope::Space { .. } => EngineId::Clotho,
            _ => EngineId::Lachesis,
        };
        let desk = Desk::default();
        // One view follows every step. The others are rebuilt at the end.
        let live = MemoryProjection::new(engine);
        for seq in 1..=random.below(60) {
            let at = random.time();
            let mut proposal = match random.below(12) {
                0 => foreign(),
                _ => random.event(engine).proposal(at),
            };
            // Any record may name a source here, also one that already fell. A
            // real seat refuses more, so this covers more.
            match random.below(4) {
                0 => proposal.made_from = vec![source(format!("talk-{}", random.below(4)))],
                1 if seq > 1 => {
                    let from = 1 + random.below(seq - 1);
                    proposal.made_from = vec![source(format!("record:{from}"))];
                }
                _ => {}
            }
            let gone = desk.fallen.lock().unwrap().iter().any(|fallen| {
                let own = proposal.made_from.first();
                own.is_some_and(|own| own.id == fallen.id)
            });
            if !gone {
                let row = record(engine, &owner, seq, proposal);
                desk.records.lock().unwrap().push(row);
            }
            match random.below(6) {
                0 => desk.withdraw(&format!("talk-{}", random.below(4))),
                1 => desk.withdraw(&format!("record:{}", 1 + random.below(seq))),
                _ => {}
            }
            if random.below(3) == 0 {
                let mark = block(sync(&desk, &live, &owner)).unwrap();
                assert_eq!(block(sync(&desk, &live, &owner)).unwrap(), mark);
            }
        }
        let expected = Naive::new(engine);
        // A view takes only what belongs in its stream.
        let kind = StreamKind::of(&owner).unwrap();
        let mut records = desk.standing();
        records.retain(
            |row| match Event::read(&row.proposal.kind, &row.proposal.body) {
                Some(event) => event.unwrap().fits(kind),
                None => true,
            },
        );
        let batch = Batch {
            reset: true,
            records,
            mark: Mark::default(),
        };
        assert!(block(expected.apply(&owner, Mark::default(), &batch)).unwrap());
        let expected = rows_of(&expected, &owner);
        block(sync(&desk, &live, &owner)).unwrap();
        assert_eq!(
            rows_of(&live, &owner),
            expected,
            "seed {seed} followed step by step"
        );
        for _ in 0..2 {
            let fresh = MemoryProjection::new(engine);
            block(sync(&desk, &fresh, &owner)).unwrap();
            assert_eq!(rows_of(&fresh, &owner), expected, "seed {seed} rebuilt");
        }
    }
}

#[test]
fn a_batch_that_cannot_be_read_or_comes_late_changes_nothing() {
    let owner = owner();
    let store = MemoryProjection::new(EngineId::Lachesis);
    let mut random = Random(7);
    let mut row = |seq| {
        let event = random.event(EngineId::Lachesis);
        record(EngineId::Lachesis, &owner, seq, event.proposal(At(seq)))
    };
    let batch = |reset, records, record| Batch {
        reset,
        records,
        mark: Mark {
            record,
            withdrawal: 0,
        },
    };
    let first = batch(false, (1..=20).map(&mut row).collect(), 20);
    assert!(block(store.apply(&owner, Mark::default(), &first)).unwrap());
    let before = rows(&store);
    assert!(!before.is_empty());
    assert!(!block(store.apply(&owner, Mark::default(), &first)).unwrap());
    let mut newer = row(22);
    newer.proposal.kind = "lachesis_shift".into();
    newer.proposal.body.0 = r#"{"feeling":"mood","shade":"low","steps":1,"decay":2}"#.into();
    for reset in [true, false] {
        let broken = batch(reset, vec![row(21), newer.clone()], 22);
        assert!(block(store.apply(&owner, first.mark, &broken)).is_err());
        assert_eq!(rows(&store), before);
        assert_eq!(block(store.mark(&owner)).unwrap(), first.mark);
    }
}

#[test]
fn a_feeling_fades_toward_zero_at_any_clock_and_never_overflows() {
    for seed in 0..5_000 {
        let mut random = Random(seed);
        let (mut mood, mut close) = (Mood::default(), Closeness::default());
        for _ in 0..random.below(20) {
            let steps = random.pick(&[1, 2, 3, -1, -2, -3, i8::MAX, i8::MIN]);
            let shade = random.pick(&[Shade::Glad, Shade::Low, Shade::Tense, Shade::Concerned]);
            mood.shift(shade, steps, random.time(), Decay::V1);
            close.shift(steps, random.time(), Decay::V1);
        }
        let (a, b) = (random.time(), random.time());
        // Passing by another moment first changes nothing.
        let end = At(a.0.max(b.0));
        assert_eq!(mood.at(a).at(end), mood.at(end), "seed {seed}");
        assert_eq!(close.at(a).at(end), close.at(end), "seed {seed}");
        // A strained or a warm relation never crosses over to the other side.
        let (then, now) = (close.at(a).band(), close.at(end).band());
        assert!(now == then || (then < now) == (then < Band::New));
    }
}

/// Everything an earlier version saved under its own kinds, in its own streams.
fn older() -> Desk {
    let old = [
        (
            "pieria",
            "persona/mara",
            "pieria_mood",
            r#"{"shade":"glad","steps":2,"decay":1,"after":"m1"}"#,
        ),
        (
            "pieria",
            "persona/mara",
            "pieria_closeness",
            r#"{"toward":"user","steps":1,"decay":1}"#,
        ),
        (
            "pieria",
            "persona/mara",
            "pieria_closeness",
            r#"{"toward":"rin","steps":-3,"decay":1}"#,
        ),
        (
            "pieria",
            "persona/mara",
            "pieria_address",
            r#"{"toward":"rin","name":"Rin","asked":true}"#,
        ),
        (
            "pieria",
            "persona/mara",
            "pieria_own",
            r#"{"kind":"preference","text":"short notes"}"#,
        ),
        (
            "pieria",
            "persona/mara",
            "pieria_own",
            r#"{"kind":"growth","text":"I rush"}"#,
        ),
        ("pieria", "mara", "pieria_case", r#"{"session":"s"}"#),
        (
            "pieria",
            "mara",
            "pieria_rule",
            r#"{"rule":"r1","recipient":"user","standing":"approved","words":{"task":"chat","home":"user","kind":"tone","text":"Be brief","version":2}}"#,
        ),
        (
            "pieria",
            "mara",
            "pieria_rule",
            r#"{"rule":"r2","recipient":"user","standing":"noted"}"#,
        ),
        (
            "pieria",
            "project/harbor",
            "pieria_rule",
            r#"{"rule":"r3","recipient":"user","standing":"conflict","words":{"task":"code","home":"user","kind":"method","text":"Use tabs","version":1,"project":"harbor"}}"#,
        ),
        ("pieria", "room", "pieria_contact", r#"{"agent":"mara"}"#),
        ("world", "world", "life_wake", r#"{"kind":"wake"}"#),
        (
            "world",
            "world",
            "life_chat",
            r#"{"kind":"chat","what":"They met at the quay."}"#,
        ),
        (
            "world",
            "world",
            "life_close",
            r#"{"kind":"close","what":null}"#,
        ),
        (
            "world",
            "world",
            "world_event",
            r#"{"event":"A heron landed."}"#,
        ),
        (
            "space/room",
            "@space:room",
            "space_made",
            r#"{"reality":"real","withdrawal":"remove_derived"}"#,
        ),
        (
            "space/room",
            "@space:room",
            "space_advice",
            r#"{"reality":"real","answer":"Leave on the 15th."}"#,
        ),
    ];
    let desk = Desk::default();
    for (seq, (engine, agent, kind, body)) in (1..).zip(old) {
        let mut row = record(EngineId::Lachesis, &owner(), seq, foreign());
        row.engine = engine.into();
        row.owner = Owner::new("app", "user", agent).unwrap();
        row.proposal.kind = kind.into();
        row.proposal.body.0 = body.into();
        row.proposal.at = At(1_000);
        desk.records.lock().unwrap().push(row);
    }
    desk
}

#[test]
fn a_view_holds_what_an_earlier_version_saved() {
    let desk = older();
    let shown = || {
        let (lachesis, clotho) = (
            MemoryProjection::new(EngineId::Lachesis),
            MemoryProjection::new(EngineId::Clotho),
        );
        let relation = |target| Scope::Relation {
            observer: "mara",
            target,
        };
        let mut out = String::new();
        for (store, scope) in [
            (&lachesis, Scope::Conversation { agent: "mara" }),
            (&lachesis, relation("user")),
            (&lachesis, relation("rin")),
            (&lachesis, Scope::Project { project: "harbor" }),
            (&lachesis, Scope::Contact),
            (&clotho, Scope::Space { space: "village" }),
            (&clotho, Scope::Space { space: "room" }),
        ] {
            let owner = stream(scope);
            block(sync(&desk, store, &owner)).unwrap();
            for section in SECTIONS {
                for (key, row) in block(store.rows(&owner, section)).unwrap() {
                    writeln!(out, "{} {key} {row}", owner.agent()).unwrap();
                }
            }
        }
        out
    };
    let expected = r#"mara r1/user {"approved_at":1000,"terms":{"home":"user","kind":"tone","recipient":"user","task":"chat"},"text":"Be brief","version":2}
mara mood {"amounts":[115200000,0,0,0],"at":1000,"decay":1}
mara insight/00000000000000000006 "I rush"
mara own/00000000000000000005 "short notes"
@relation:4:mara:user closeness {"amounts":[864000000],"at":1000,"decay":1}
@relation:4:mara:rin closeness {"amounts":[-2592000000],"at":1000,"decay":1}
@relation:4:mara:rin address {"name":"Rin","register":null}
@project:harbor r3/user {"approved_at":1000,"held":true,"terms":{"home":"user","kind":"method","project":"harbor","recipient":"user","task":"code"},"text":"Use tabs","version":1}
@contact record:11 1000
@space:village 00000000000000000013 {"at":1000,"reality":"fiction","text":"They met at the quay."}
@space:village 00000000000000000015 {"at":1000,"reality":"fiction","text":"A heron landed."}
@space:room space {"reality":"real","withdrawal":"remove_derived"}
@space:room 00000000000000000017 {"at":1000,"reality":"real","text":"Leave on the 15th."}
"#;
    assert_eq!(shown(), expected);

    // New records join the old ones in one sum.
    let mara = owner();
    let row = |seq, kind: &str, body: &str| {
        let mut row = record(EngineId::Lachesis, &mara, seq, foreign());
        row.engine = "pieria".into();
        row.proposal.kind = kind.into();
        row.proposal.body.0 = body.into();
        row.proposal.at = At(1_000);
        desk.records.lock().unwrap().push(row);
    };
    row(
        18,
        "lachesis_shift",
        r#"{"feeling":"mood","shade":"glad","steps":1,"decay":1}"#,
    );
    let text = shown();
    assert!(text.contains(r#"{"amounts":[172800000,0,0,0]"#), "{text}");
    desk.withdraw("record:1");
    assert!(shown().contains(r#"{"amounts":[57600000,0,0,0]"#));
}

#[test]
fn a_record_that_lands_while_the_streams_are_read_is_never_passed_over() {
    /// Writes to the first stream while the second one is read.
    struct Busy(Desk, AtomicBool);
    impl RecordReader for Busy {
        fn read<'a>(
            &'a self,
            engine: &'a str,
            owner: &'a Owner,
            after: u64,
            limit: usize,
        ) -> BoxFuture<'a, Result<Vec<Record>, Unsure>> {
            if owner.agent() == "persona/mara" && !self.1.swap(true, Ordering::Relaxed) {
                for (seq, at) in [(20, "mara"), (21, "persona/mara")] {
                    let mut row = record(EngineId::Lachesis, owner, seq, foreign());
                    row.engine = "pieria".into();
                    row.owner = Owner::new("app", "user", at).unwrap();
                    row.proposal.kind = "pieria_own".into();
                    row.proposal.body.0 = format!(r#"{{"kind":"growth","text":"{at}"}}"#);
                    self.0.records.lock().unwrap().push(row);
                }
            }
            self.0.read(engine, owner, after, limit)
        }
        fn done<'a>(
            &'a self,
            _: &'a str,
            _: &'a Owner,
            _: u64,
            _: usize,
        ) -> BoxFuture<'a, Result<Vec<(u64, StepKey)>, Unsure>> {
            unreachable!("a view asks for no steps")
        }
        fn fallen<'a>(
            &'a self,
            sources: &'a [SourceRef],
        ) -> BoxFuture<'a, Result<Vec<SourceRef>, Unsure>> {
            self.0.fallen(sources)
        }
        fn fallen_since(
            &self,
            after: u64,
            limit: usize,
        ) -> BoxFuture<'_, Result<Vec<(u64, SourceRef)>, Unsure>> {
            self.0.fallen_since(after, limit)
        }
    }
    let seat = Busy(older(), AtomicBool::new(false));
    let store = MemoryProjection::new(EngineId::Lachesis);
    let mark = block(sync(&seat, &store, &owner())).unwrap();
    assert_eq!(mark.record, 21);
    let text = format!("{:?}", rows(&store));
    assert!(text.contains("insight/00000000000000000020"), "{text}");
}

#[test]
fn a_rule_outlives_its_talk_and_a_basis_never_ties_a_record_to_its_source() {
    let source = |id: &str| SourceRef {
        id: id.into(),
        revision: 1,
    };
    let owner = owner();
    let mut kept = 0;
    for seed in 0..2_000 {
        let mut random = Random(seed);
        let event = random.event(EngineId::Lachesis);
        let step = Step {
            engine: "lachesis".into(),
            owner: match &event {
                Event::Contact(_) => stream(Scope::Contact),
                Event::Address(_) => near(),
                Event::Shift(shift) if shift.feeling == Feeling::Closeness => near(),
                _ => owner.clone(),
            },
            key: StepKey("step".into()),
            basis: vec![],
            seen: None,
        };
        let admitted = |proposal| admit(&step, &[proposal], |_| None, None);
        // Every generated event names the talk as basis, if it can.
        let free = event.proposal(random.time());
        assert!(free.made_from.is_empty());
        assert_eq!(admitted(free.clone()), Ok(()), "seed {seed}");
        let tied = admitted(event.derived(At(1), vec![source("talk")]));
        let stands_alone = matches!(
            event,
            Event::Rule(_) | Event::RuleEnded(_) | Event::Contact(_)
        );
        let expected = if stands_alone {
            Err(Refusal::NotAllowed)
        } else {
            Ok(())
        };
        assert_eq!(tied, expected, "seed {seed}");

        let desk = Desk::default();
        let row = record(EngineId::Lachesis, &owner, 1, free);
        desk.records.lock().unwrap().push(row);
        let store = MemoryProjection::new(EngineId::Lachesis);
        block(sync(&desk, &store, &owner)).unwrap();
        let before = rows(&store);
        desk.withdraw("talk");
        block(sync(&desk, &store, &owner)).unwrap();
        assert_eq!(rows(&store), before, "seed {seed}");
        kept += block(rules(&store, &owner)).unwrap().len();
    }
    assert!(kept > 300, "{kept} rules stood");
}

fn near() -> Owner {
    stream(Scope::Relation {
        observer: "mara",
        target: "rin",
    })
}

fn median(mut times: Vec<Duration>) -> Duration {
    times.sort();
    times[times.len() / 2]
}

/// `cargo test --release -p psys-outlets --features projections --test projection -- --ignored --nocapture`
#[test]
#[ignore = "a measurement, not a check"]
fn how_long_a_memory_view_takes() {
    let owner = owner();
    for (name, engine) in [
        ("Lachesis", EngineId::Lachesis),
        ("Clotho", EngineId::Clotho),
    ] {
        for count in [1_000, 5_000] {
            let mut random = Random(count);
            let all: Vec<_> = (1..=count + 50)
                .map(|seq| record(engine, &owner, seq, random.event(engine).proposal(At(seq))))
                .collect();
            let (old, new) = all.split_at(usize::try_from(count).unwrap());
            let mark = |record| Mark {
                record,
                withdrawal: 0,
            };
            let mut times = BTreeMap::<&str, Vec<Duration>>::new();
            let whole = Batch {
                reset: true,
                records: old.to_vec(),
                mark: mark(count),
            };
            for _ in 0..11 {
                let stores: [(&str, &str, Box<dyn ProjectionStore>); 2] = [
                    (
                        "rebuild plain",
                        "follow plain",
                        Box::new(Naive::new(engine)),
                    ),
                    ("rebuild", "follow", Box::new(MemoryProjection::new(engine))),
                ];
                let mut ends = Vec::new();
                for (rebuild, follow, store) in stores {
                    let start = Instant::now();
                    assert!(block(store.apply(&owner, Mark::default(), &whole)).unwrap());
                    times.entry(rebuild).or_default().push(start.elapsed());
                    let start = Instant::now();
                    for one in new {
                        let batch = Batch {
                            reset: false,
                            records: vec![one.clone()],
                            mark: mark(one.seq),
                        };
                        assert!(block(store.apply(&owner, mark(one.seq - 1), &batch)).unwrap());
                    }
                    times.entry(follow).or_default().push(start.elapsed() / 50);
                    ends.push(rows(store.as_ref()));
                }
                assert_eq!(ends[0], ends[1]);
            }
            for (what, times) in times {
                println!("{name} {count} {what}: median {:?}, n=11", median(times));
            }
        }
    }
}

/// A stopped matter and a supposition that failed are history: the records stay, and the view
/// shows nothing of them, whatever came late.
#[test]
fn a_view_shows_nothing_of_a_matter_that_was_stopped() {
    let owner = stream(Scope::Space { space: "plan" });
    let say = |seq, kind: &str, matter: &str, reality: &str| {
        let body = serde_json::json!({"v":1,"space":"plan","reality":reality,"matter":matter,
            "say":format!("{matter} {seq}"),"answer":format!("{matter} {seq}")});
        Record {
            seq,
            engine: "space/plan".into(),
            owner: owner.clone(),
            key: StepKey(format!("{matter}/{seq}")),
            proposal: Proposal {
                kind: kind.into(),
                at: At(seq),
                body: psys_outlets::Json(body.to_string()),
                made_from: vec![],
            },
        }
    };
    for (reality, left) in [
        ("hypothetical", vec!["stands 2"]),
        // What a room on real work could not finish still happened.
        ("real", vec!["stands 2", "failed 3"]),
    ] {
        let desk = Desk::default();
        desk.records.lock().unwrap().extend([
            say(1, "space_turn", "stopped", reality),
            say(2, "space_turn", "stands", reality),
            say(3, "space_turn", "failed", reality),
            say(4, "space_stopped", "stopped", reality),
            say(5, "space_gave_up", "failed", reality),
            say(6, "space_advice", "stopped", reality),
        ]);
        let view = MemoryProjection::new(EngineId::Clotho);
        block(sync(&desk, &view, &owner)).unwrap();
        let shown = block(events(&view, &owner)).unwrap();
        let shown: Vec<_> = shown.into_iter().map(|row| row.text).collect();
        assert_eq!(shown, left);
        assert_eq!(desk.standing().len(), 6);
    }
}

#[test]
fn a_space_rests_until_it_is_opened_again_and_a_forgotten_one_never_returns() {
    let owner = stream(Scope::Space { space: "plan" });
    let opened = Event::SpaceOpened(SpaceOpened {
        reality: Reality::Hypothetical,
        withdrawal: Withdrawal::RemoveDerived,
    });
    let ended = |how| Event::SpaceEnded(SpaceEnded { how, matter: None });
    let (stopped, forgotten) = (ended(Ending::Stopped), ended(Ending::Forgotten));
    let desk = Desk::default();
    let view = MemoryProjection::new(EngineId::Clotho);
    let steps = [
        (&opened, None),
        (&stopped, Some(Ending::Stopped)),
        (&opened, None),
        (&forgotten, Some(Ending::Forgotten)),
        (&opened, Some(Ending::Forgotten)),
        (&stopped, Some(Ending::Forgotten)),
    ];
    for (seq, (event, expected)) in (1..).zip(steps) {
        let row = Record {
            seq,
            engine: "clotho".into(),
            owner: owner.clone(),
            key: StepKey(seq.to_string()),
            proposal: event.proposal(At(seq)),
        };
        desk.records.lock().unwrap().push(row);
        block(sync(&desk, &view, &owner)).unwrap();
        let row = block(space(&view, &owner)).unwrap().unwrap();
        assert_eq!((row.ended, row.reality), (expected, Reality::Hypothetical));
    }
}
