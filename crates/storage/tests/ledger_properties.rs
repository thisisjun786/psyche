// SPDX-License-Identifier: AGPL-3.0-only
//! A ledger that stays open remembers what it has read. Whatever happens to the
//! file, it says what one that reads the whole log again says.
mod common;
use common::Temp;
use proptest::{collection::vec, prelude::*};
use psys_storage::recovery::{Error, Ledger, Stage};
use std::{
    collections::BTreeMap,
    fs,
    sync::atomic::{AtomicU32, Ordering},
    time::Duration,
};

const KEYS: [&str; 3] = ["mail", "call", "post\t7\n"];
const SEATS: [&str; 2] = ["one", "two"];

/// One step of one of three holders. Two share what they have read, and the
/// third stands for another program at the same log.
#[derive(Clone, Debug)]
enum Step {
    Begin(usize, u32),
    Record(usize, u32, Stage),
    Dispatch(usize, bool),
    Withdraw(usize, u32),
    Exclude(usize, String),
    Reopen,
    /// Another byte somewhere, the last event cut off, or the first line twice.
    Damage(u8, prop::sample::Index),
    /// Another program stopped somewhere in its next event.
    Crash(prop::sample::Index),
}

fn stage() -> impl Strategy<Value = Stage> {
    prop_oneof![
        Just(Stage::Planned),
        Just(Stage::Uncertain),
        ".{0,6}".prop_map(Stage::Delivered),
        any::<Option<u64>>().prop_map(|retry_ms| Stage::Failed { retry_ms }),
    ]
}

fn step() -> impl Strategy<Value = Step> {
    let key = 0..KEYS.len();
    prop_oneof![
        4 => (key.clone(), 0u32..5).prop_map(|(key, number)| Step::Begin(key, number)),
        6 => (key.clone(), 0u32..5, stage())
            .prop_map(|(key, number, stage)| Step::Record(key, number, stage)),
        2 => (key, any::<bool>()).prop_map(|(key, sent)| Step::Dispatch(key, sent)),
        1 => (0..SEATS.len(), 0u32..9).prop_map(|(seat, id)| Step::Withdraw(seat, id)),
        1 => (0..SEATS.len(), ".{0,4}").prop_map(|(seat, kinds)| Step::Exclude(seat, kinds)),
        1 => Just(Step::Reopen),
        1 => (0u8..3, any::<prop::sample::Index>()).prop_map(|(how, at)| Step::Damage(how, at)),
        1 => any::<prop::sample::Index>().prop_map(Step::Crash),
    ]
}

/// Everything that a caller can ask a ledger.
fn said(log: &Ledger) -> String {
    let keys = KEYS.map(|key| (log.standing(key), log.attempts(key)));
    let rules = SEATS.map(|seat| log.exclusions_for(seat, "owner"));
    let (head, review) = (log.checkpoint(), log.pending_review());
    format!(
        "{keys:?} {rules:?} {head:?} {review:?} {:?}",
        log.last_change()
    )
}

fn open(attempts: &BTreeMap<u32, Stage>) -> usize {
    let last = attempts.values().next_back();
    usize::from(matches!(
        last,
        Some(Stage::Dispatching | Stage::Uncertain | Stage::Failed { retry_ms: None })
    ))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    #[test]
    fn what_is_remembered_is_what_the_whole_log_says(steps in vec((0usize..3, step()), 1..28)) {
        let dir = Temp::new();
        let first = Ledger::create(&dir.0).unwrap();
        let other = Ledger::open(&dir.0, first.checkpoint().unwrap()).unwrap();
        let mut holders = [first.clone(), first, other];
        let (file, witness) = (dir.0.join("recovery.log"), dir.0.join("recovery.head"));
        for (who, step) in steps {
            let log = &holders[who];
            let before = KEYS.map(|key| log.attempts(key).unwrap());
            match step {
                Step::Begin(key, number) => {
                    let arrived = before[key].values().any(|s| matches!(s, Stage::Delivered(_)));
                    let began = log.begin(KEYS[key], number);
                    if arrived {
                        prop_assert!(matches!(began, Err(Error::AlreadyDelivered)));
                    } else if open(&before[key]) > 0 {
                        prop_assert!(matches!(began, Err(Error::AlreadyStarted)));
                    }
                    if began.is_ok() {
                        let after = log.attempts(KEYS[key]).unwrap();
                        prop_assert_eq!(after.last_key_value(), Some((&number, &Stage::Dispatching)));
                    }
                }
                Step::Record(key, number, stage) => {
                    let length = fs::metadata(&file).unwrap().len();
                    log.record(KEYS[key], number, stage.clone()).unwrap();
                    let written = fs::metadata(&file).unwrap().len();
                    let after = log.attempts(KEYS[key]).unwrap();
                    // Only news makes the log longer, and none of it twice.
                    prop_assert_eq!(after == before[key], written == length);
                    log.record(KEYS[key], number, stage).unwrap();
                    prop_assert_eq!(fs::metadata(&file).unwrap().len(), written);
                }
                Step::Dispatch(key, sent) => {
                    let mut calls = 0;
                    let _ = log.dispatch(KEYS[key], || {
                        calls += 1;
                        if sent { Ok(()) } else { Err(std::io::Error::other("no reply")) }
                    });
                    let busy = open(&before[key]) > 0
                        || before[key].values().any(|s| matches!(s, Stage::Delivered(_)));
                    prop_assert_eq!(calls, i32::from(!busy));
                }
                Step::Withdraw(seat, id) => {
                    let source = format!("record:{id}");
                    log.withdraw(&log.id().to_string(), SEATS[seat], &source).unwrap();
                }
                Step::Exclude(seat, kinds) => {
                    log.exclude(SEATS[seat], "owner", &kinds).unwrap();
                    prop_assert_eq!(log.exclusions_for(SEATS[seat], "owner").unwrap(), Some(kinds));
                }
                Step::Reopen => {
                    let mark = log.checkpoint().unwrap();
                    holders[who] = Ledger::open(&dir.0, mark).unwrap();
                }
                Step::Damage(how, at) => {
                    let good = (fs::read(&file).unwrap(), fs::read(&witness).unwrap());
                    let mut bad = good.0.clone();
                    match how {
                        0 => bad[at.index(good.0.len())] ^= 1,
                        1 => {
                            bad.pop();
                            let end = bad.iter().rposition(|b| *b == b'\n').map_or(0, |n| n + 1);
                            bad.truncate(end);
                        }
                        _ => bad.extend_from_within(..=good.0.iter().position(|b| *b == b'\n').unwrap()),
                    }
                    // Some kernels move the times of a file only every few ms.
                    std::thread::sleep(Duration::from_millis(12));
                    fs::write(&file, &bad).unwrap();
                    for log in &holders {
                        prop_assert!(log.checkpoint().is_err() && log.begin("new", 1).is_err());
                    }
                    prop_assert_eq!(fs::read(&file).unwrap(), bad);
                    fs::write(&file, good.0).unwrap();
                    fs::write(&witness, good.1).unwrap();
                }
                Step::Crash(at) => {
                    let good = fs::read(&file).unwrap();
                    let line = good.split_inclusive(|b| *b == b'\n').next_back().unwrap();
                    let mut cut = good.clone();
                    cut.extend_from_slice(&line[..=at.index(line.len() - 1)]);
                    fs::write(&file, cut).unwrap();
                    // Whoever comes first drops it, and nobody remembers it.
                    log.checkpoint().unwrap();
                    prop_assert_eq!(fs::read(&file).unwrap(), good);
                }
            }
            // An arrival stays, whatever comes after it.
            for (key, before) in KEYS.iter().zip(before) {
                let after = holders[who].attempts(key).unwrap();
                for (number, stage) in before {
                    if let Stage::Delivered(_) = stage {
                        prop_assert_eq!(after.get(&number), Some(&stage));
                    }
                }
            }
            let mark = holders[2].checkpoint().unwrap();
            let whole = said(&Ledger::open(&dir.0, mark).unwrap());
            for log in &holders {
                prop_assert_eq!(said(log), &*whole);
            }
        }
    }
}

/// Many at once, in this program and in others. Each attempt is given out once.
#[test]
fn an_attempt_goes_to_one_of_many_that_ask_at_the_same_time() {
    let dir = Temp::new();
    let first = Ledger::create(&dir.0).unwrap();
    let mark = first.checkpoint().unwrap();
    let given: Vec<_> = (0..40).map(|_| AtomicU32::new(0)).collect();
    let keys: Vec<_> = (0..40).map(|n| format!("mail {n}")).collect();
    let holders = [0, 1, 0, 1, 0, 1, 0, 1].map(|other| match other {
        0 => first.clone(),
        _ => Ledger::open(&dir.0, mark).unwrap(),
    });
    std::thread::scope(|scope| {
        for shared in holders {
            let (given, keys) = (&given, &keys);
            scope.spawn(move || {
                for (key, given) in keys.iter().zip(given) {
                    loop {
                        match shared.begin(key, 1) {
                            Ok(()) => given.fetch_add(1, Ordering::SeqCst),
                            Err(Error::AlreadyStarted) => break,
                            Err(Error::Busy) => {
                                std::thread::yield_now();
                                continue;
                            }
                            Err(error) => panic!("{error}"),
                        };
                        break;
                    }
                }
            });
        }
    });
    assert!(given.iter().all(|given| given.load(Ordering::SeqCst) == 1));
    let whole = Ledger::open(&dir.0, first.checkpoint().unwrap()).unwrap();
    for key in &keys {
        assert_eq!(first.standing(key).unwrap(), Some((1, Stage::Dispatching)));
        assert_eq!(whole.standing(key).unwrap(), first.standing(key).unwrap());
    }
}

/// The event is in the log and its checkpoint is not, as on a full disk.
#[test]
fn an_event_that_was_written_half_is_read_again_and_not_remembered() {
    let dir = Temp::new();
    let host = Temp::new();
    let checkpoint = host.0.join("checkpoint");
    Ledger::create_tracked(&dir.0, &checkpoint).unwrap();
    // It can be read. A new one cannot be put beside it, because its name would
    // be longer than any file system allows.
    let long = host.0.join("c".repeat(250));
    fs::copy(&checkpoint, &long).unwrap();
    let log = Ledger::open_tracked(&dir.0, &long).unwrap();
    assert_eq!(log.standing("mail").unwrap(), None);
    assert!(log.begin("mail", 1).is_err());
    // What was written counts, here and for everybody else.
    let whole = Ledger::open_tracked(&dir.0, &checkpoint).unwrap();
    fs::copy(&checkpoint, &long).unwrap();
    assert_eq!(log.standing("mail").unwrap(), Some((1, Stage::Dispatching)));
    assert_eq!(said(&whole), said(&log));
}
