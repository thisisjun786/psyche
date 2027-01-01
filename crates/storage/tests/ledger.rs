// SPDX-License-Identifier: AGPL-3.0-only
mod common;
use common::Temp;
use psys_storage::recovery::{Error, Ledger};
use std::{
    fs,
    sync::atomic::{AtomicUsize, Ordering},
};

#[test]
fn uncertain_deliveries_are_not_retried_even_after_reopen() {
    let dir = Temp::new();
    let log = Ledger::create(&dir.0).unwrap();
    let sent = AtomicUsize::new(0);
    let send = || {
        sent.fetch_add(1, Ordering::SeqCst);
        Ok(())
    };
    log.dispatch("mail-7", send).unwrap();
    assert!(
        log.dispatch::<()>("mail-8", || Err(std::io::Error::other("no reply")))
            .is_err()
    );
    let mark = log.checkpoint().unwrap();
    let reopened = Ledger::open(&dir.0, mark).unwrap();
    for key in ["mail-7", "mail-8"] {
        assert!(matches!(
            reopened.dispatch(key, send),
            Err(Error::AlreadyStarted)
        ));
    }
    assert_eq!(sent.load(Ordering::SeqCst), 1);
}

#[test]
fn missing_wrong_truncated_and_rolled_back_ledger_fail_closed() {
    let dir = Temp::new();
    let other = Temp::new();
    let log = Ledger::create(&dir.0).unwrap();
    let path = dir.0.join("recovery.log");
    let old = fs::read(&path).unwrap();
    let id = log.id().to_string();
    log.withdraw(&id, "seat A", "word\nquote").unwrap();
    let mark = log.checkpoint().unwrap();
    let mut torn = fs::read(&path).unwrap();
    let another = Ledger::create(&other.0).unwrap();
    assert!(another.withdraw(&id, "seat A", "word").is_err());
    assert!(Ledger::open(&other.0, mark).is_err());
    assert!(Ledger::create(&dir.0).is_err());
    fs::write(&path, old).unwrap();
    assert!(log.pending_review().is_err());
    assert!(Ledger::open(&dir.0, mark).is_err());
    torn.pop();
    fs::write(&path, torn).unwrap();
    assert!(Ledger::open(&dir.0, mark).is_err());
    fs::remove_file(&path).unwrap();
    assert!(
        log.dispatch::<()>("blocked", || panic!("sent with missing ledger"))
            .is_err()
    );
}

#[test]
fn a_live_reader_rejects_joint_rollback_of_the_log_and_its_witness() {
    let dir = Temp::new();
    let log = Ledger::create(&dir.0).unwrap();
    let reader = log.clone();
    let file = dir.0.join("recovery.log");
    let witness = dir.0.join("recovery.head");
    let previous = (fs::read(&file).unwrap(), fs::read(&witness).unwrap());
    log.withdraw(&log.id().to_string(), "seat", "source")
        .unwrap();
    fs::write(file, previous.0).unwrap();
    fs::write(witness, previous.1).unwrap();
    assert!(matches!(reader.checkpoint(), Err(Error::Ledger)));
}

#[test]
fn tracked_checkpoint_outlives_both_ledger_files() {
    let dir = Temp::new();
    let host = Temp::new();
    let checkpoint = host.0.join("checkpoint");
    let log = Ledger::create_tracked(&dir.0, &checkpoint).unwrap();
    let file = dir.0.join("recovery.log");
    let witness = dir.0.join("recovery.head");
    let previous = (fs::read(&file).unwrap(), fs::read(&witness).unwrap());
    log.withdraw(&log.id().to_string(), "seat", "source")
        .unwrap();
    Ledger::open_tracked(&dir.0, &checkpoint).unwrap();
    fs::write(file, previous.0).unwrap();
    fs::write(witness, previous.1).unwrap();
    assert!(Ledger::open_tracked(&dir.0, &checkpoint).is_err());
    fs::remove_file(&checkpoint).unwrap();
    assert!(Ledger::open_tracked(&dir.0, &checkpoint).is_err());
}

#[test]
fn a_synced_log_repairs_only_proven_ancestors_after_an_interruption() {
    let dir = Temp::new();
    let host = Temp::new();
    let checkpoint = host.0.join("checkpoint");
    let log = Ledger::create_tracked(&dir.0, &checkpoint).unwrap();
    let witness = dir.0.join("recovery.head");
    let before = fs::read(&checkpoint).unwrap();
    log.withdraw(&log.id().to_string(), "seat", "source")
        .unwrap();
    let latest = fs::read(&checkpoint).unwrap();
    fs::write(&checkpoint, &before).unwrap();
    Ledger::open_tracked(&dir.0, &checkpoint).unwrap();
    assert_eq!(fs::read(&checkpoint).unwrap(), latest);
    fs::write(&witness, &before).unwrap();
    fs::write(&checkpoint, &before).unwrap();
    log.checkpoint().unwrap();
    assert_eq!(fs::read(&witness).unwrap(), latest);
    assert_eq!(fs::read(&checkpoint).unwrap(), latest);
    fs::write(&checkpoint, [0; 32]).unwrap();
    assert!(log.checkpoint().is_err());
    assert!(Ledger::open_tracked(&dir.0, &checkpoint).is_err());
}

#[test]
fn first_enrollment_can_resume_only_before_any_event() {
    let dir = Temp::new();
    let host = Temp::new();
    let checkpoint = host.0.join("checkpoint");
    let initial = Ledger::create(&dir.0).unwrap();
    let log = Ledger::create_tracked(&dir.0, &checkpoint).unwrap();
    assert_eq!(log.id(), initial.id());
    log.withdraw(&log.id().to_string(), "seat", "source")
        .unwrap();
    fs::remove_file(&checkpoint).unwrap();
    assert!(Ledger::create_tracked(&dir.0, &checkpoint).is_err());
}

/// The act may succeed, fail, or take the whole program down. Whatever happens
/// around it, a key reaches the outside at most once.
#[test]
fn no_order_of_failures_and_restarts_sends_a_key_twice() {
    // Each round waits for the disk most of the time, so they run side by side.
    let blocked: u32 = std::thread::scope(|scope| {
        let rounds: Vec<_> = (0..8)
            .map(|seed| scope.spawn(move || attempts(seed)))
            .collect();
        rounds.into_iter().map(|round| round.join().unwrap()).sum()
    });
    assert!(blocked > 500, "{blocked}");
}

/// How often one random history asked for a key again.
fn attempts(seed: u64) -> u32 {
    // SplitMix64, so that a failure can be repeated from its seed.
    let mut state = seed;
    let mut below = |end: u64| {
        state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut n = state;
        n = (n ^ (n >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        n = (n ^ (n >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (n ^ (n >> 31)) % end
    };
    let mut blocked = 0;
    let dir = Temp::new();
    let mut log = Ledger::create(&dir.0).unwrap();
    let mut sent = std::collections::BTreeMap::<String, u32>::new();
    for step in 0..150 {
        let key = format!("promise\t{}\n", below(60));
        let known = sent.contains_key(&key);
        let mut calls = 0;
        let how = below(5);
        let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            log.dispatch(&key, || {
                calls += 1;
                match how {
                    0 => Err(std::io::Error::other("no reply")),
                    1 => std::panic::resume_unwind(Box::new("the program ends")),
                    _ => Ok(()),
                }
            })
        }));
        assert_eq!(calls, u32::from(!known), "seed {seed} step {step}");
        if known {
            blocked += 1;
            assert!(matches!(done, Ok(Err(Error::AlreadyStarted))));
        } else {
            assert_eq!(matches!(done, Ok(Ok(()))), how > 1);
        }
        *sent.entry(key).or_default() += calls;
        match below(6) {
            0 => log = Ledger::open(&dir.0, log.checkpoint().unwrap()).unwrap(),
            1 => log.withdraw(&log.id().to_string(), "seat", "talk").unwrap(),
            _ => {}
        }
    }
    assert!(sent.values().all(|calls| *calls == 1));
    blocked
}
