// SPDX-License-Identifier: AGPL-3.0-only
//! The rebuilt views of random ledgers, against a plain store and against the
//! rules that hold for every ledger. A failure names its seed.
use psys_outlets::{
    At, BoxFuture, Owner,
    canon::{Decay, Event, FULL, Feeling, admit},
    commit::{Record, RecordReader, Refusal, Step, StepKey, Unsure},
    outlets::SourceRef,
    projection::{
        Batch, Level, Mark, MemoryProjection, ProjectionStore, Section, level, rules, sync,
    },
    projection_test::{
        oracle::{Naive, Random, foreign, record},
        stream,
    },
    seat_test::block,
    stream::{EngineId, Scope},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Mutex,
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
    let mut all = Vec::new();
    for section in SECTIONS {
        let own = block(store.rows(&owner(), section)).unwrap();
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
        _: &'a str,
        _: &'a Owner,
        after: u64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<Record>, Unsure>> {
        Box::pin(async move {
            let rows = self.standing().into_iter().filter(|r| r.seq > after);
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
    let owner = owner();
    let source = |id: String| SourceRef { id, revision: 1 };
    for seed in 0..2_000 {
        let mut random = Random(seed);
        let engine = random.pick(&[EngineId::Lachesis, EngineId::Clotho]);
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
        let batch = Batch {
            reset: true,
            records: desk.standing(),
            mark: Mark::default(),
        };
        assert!(block(expected.apply(&owner, Mark::default(), &batch)).unwrap());
        let expected = rows(&expected);
        block(sync(&desk, &live, &owner)).unwrap();
        assert_eq!(rows(&live), expected, "seed {seed} followed step by step");
        for _ in 0..2 {
            let fresh = MemoryProjection::new(engine);
            block(sync(&desk, &fresh, &owner)).unwrap();
            assert_eq!(rows(&fresh), expected, "seed {seed} rebuilt");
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
    newer.proposal.body.0 = r#"{"feeling":"mood","delta":1,"decay":2}"#.into();
    for reset in [true, false] {
        let broken = batch(reset, vec![row(21), newer.clone()], 22);
        assert!(block(store.apply(&owner, first.mark, &broken)).is_err());
        assert_eq!(rows(&store), before);
        assert_eq!(block(store.mark(&owner)).unwrap(), first.mark);
    }
}

#[test]
fn a_feeling_stays_in_range_fades_toward_zero_and_never_overflows() {
    let mut random = Random(1);
    for seed in 0..20_000 {
        let which = random.pick(&[Feeling::Mood, Feeling::Closeness]);
        // Also levels no record can reach, as in a damaged row.
        let wild = i32::from_ne_bytes((random.number() as u32).to_ne_bytes());
        let level = random.pick(&[0, 1, -1, 999, FULL, -FULL, i32::MAX, i32::MIN, wild]);
        let (a, b) = (random.time().0, random.time().0);
        let (soon, late) = (a.min(b), a.max(b));
        let after = |level, ms| i64::from(Decay::V1.after(which, level, ms));
        assert_eq!(after(level, 0), i64::from(level));
        let (near, far) = (after(level, soon), after(level, late));
        assert!(near.abs() <= i64::from(level).abs() && far.abs() <= near.abs());
        assert!(near * i64::from(level) >= 0 && far * i64::from(level) >= 0);
        if level != i32::MIN {
            assert_eq!(after(-level, soon), -near, "seed {seed}");
        }
        // A clock that went back reads the level as it stands.
        let row = Level {
            level,
            at: late,
            decay: Decay::V1,
        };
        assert_eq!(row.read(which, At(soon)), level);
    }

    let owner = owner();
    for seed in 0..1_000 {
        let mut random = Random(seed);
        let store = MemoryProjection::new(EngineId::Lachesis);
        let records = (1..=1 + random.below(40)).map(|seq| {
            let at = random.time();
            record(
                EngineId::Lachesis,
                &owner,
                seq,
                random.event(EngineId::Lachesis).proposal(at),
            )
        });
        let batch = Batch {
            reset: false,
            records: records.collect(),
            mark: Mark::default(),
        };
        assert!(block(store.apply(&owner, Mark::default(), &batch)).unwrap());
        for which in [Feeling::Mood, Feeling::Closeness] {
            let now = random.time();
            let read = || block(level(&store, &owner, which, now)).unwrap();
            assert!((-FULL..=FULL).contains(&read()), "seed {seed}");
            assert_eq!(read(), read());
        }
    }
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
