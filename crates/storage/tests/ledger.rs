// SPDX-License-Identifier: AGPL-3.0-only
mod common;
use common::Temp;
use psys_storage::recovery::{Checkpoint, Error, Ledger, Stage};
use std::{
    fs,
    sync::atomic::{AtomicUsize, Ordering},
};

/// A refusal with a time from when it may be tried again.
const AT_7: Stage = Stage::Failed { retry_ms: Some(7) };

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
    // That one began is no proof that it arrived.
    let again = reopened.dispatch("mail-7", send);
    assert!(matches!(again, Err(Error::AlreadyDelivered)));
    let again = reopened.dispatch("mail-8", send);
    assert!(matches!(again, Err(Error::AlreadyStarted)));
    assert_eq!(sent.load(Ordering::SeqCst), 1);
    let standing = |key| reopened.standing(key).unwrap();
    assert_eq!(
        standing("mail-7"),
        Some((1, Stage::Delivered(String::new())))
    );
    assert_eq!(standing("mail-8"), Some((1, Stage::Uncertain)));
    assert_eq!(standing("mail-9"), None);
}

#[test]
fn a_later_attempt_leaves_the_earlier_ones_as_they_were() {
    let dir = Temp::new();
    let log = Ledger::create(&dir.0).unwrap();
    let stopped = |result| matches!(result, Err(Error::AlreadyStarted));
    assert!(stopped(log.begin("mail", 0)));
    log.begin("mail", 1).unwrap();
    // Begun and nothing else, as after the end of the program.
    assert_eq!(log.standing("mail").unwrap(), Some((1, Stage::Dispatching)));
    assert!(stopped(log.begin("mail", 2)));
    log.record("mail", 1, AT_7).unwrap();
    assert!(stopped(log.begin("mail", 1)));
    log.begin("mail", 2).unwrap();
    log.record("mail", 2, Stage::Uncertain).unwrap();
    assert!(stopped(log.begin("mail", 3)));
    // Somebody accepts that it may arrive twice.
    log.record("mail", 3, Stage::Planned).unwrap();
    log.begin("mail", 3).unwrap();
    // News that says less, or comes twice, writes nothing.
    log.record("mail", 3, Stage::Failed { retry_ms: None })
        .unwrap();
    let length = || fs::metadata(dir.0.join("recovery.log")).unwrap().len();
    let before = length();
    for (number, stage) in [
        (2, Stage::Planned),
        (3, Stage::Failed { retry_ms: Some(9) }),
        (3, Stage::Uncertain),
    ] {
        log.record("mail", number, stage).unwrap();
    }
    assert_eq!(length(), before);
    let log = Ledger::open(&dir.0, log.checkpoint().unwrap()).unwrap();
    let all: Vec<_> = log.attempts("mail").unwrap().into_iter().collect();
    let expected = [
        (1, AT_7),
        (2, Stage::Uncertain),
        (3, Stage::Failed { retry_ms: None }),
    ];
    assert_eq!(all, expected);
    // The proof for the second one comes late, and ends the delivery for good.
    let proof = Stage::Delivered("post-7\n\t".into());
    log.record("mail", 2, proof.clone()).unwrap();
    log.record("mail", 2, AT_7).unwrap();
    assert_eq!(log.standing("mail").unwrap(), Some((2, proof)));
    assert!(matches!(log.begin("mail", 4), Err(Error::AlreadyDelivered)));
}

/// Append one event as another version of this program would.
fn append(dir: &Temp, log: &Ledger, event: &str) -> Ledger {
    use sha2::{Digest, Sha256};
    use std::io::Write;
    let mark = log.checkpoint().unwrap();
    let line = format!("{}\t{event}", mark.head);
    let head = psys_storage::large_files::Sha256(Sha256::digest(line).into());
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(dir.0.join("recovery.log"))
        .unwrap();
    writeln!(file, "{head}\t{event}").unwrap();
    fs::write(dir.0.join("recovery.head"), head.0).unwrap();
    let ledger = mark.ledger;
    Ledger::open(&dir.0, Checkpoint { ledger, head }).unwrap()
}

#[test]
fn an_old_start_is_uncertain_and_an_unknown_format_sends_nothing() {
    use sha2::{Digest, Sha256};
    let dir = Temp::new();
    let log = Ledger::create(&dir.0).unwrap();
    let key = psys_storage::large_files::Sha256(Sha256::digest("old").into());
    let log = append(&dir, &log, &format!("start\t{key}"));
    assert_eq!(log.standing("old").unwrap(), Some((1, Stage::Uncertain)));
    let again = log.dispatch::<()>("old", || panic!("sent again"));
    assert!(matches!(again, Err(Error::AlreadyStarted)));

    let log = append(&dir, &log, "attempt\t3\tsomething\telse");
    let unknown = |error: Error| matches!(&error, Error::Format(f) if f == "3");
    let sent = log.dispatch::<()>("new", || panic!("sent on an unknown format"));
    assert!(unknown(sent.unwrap_err()));
    assert!(unknown(log.begin("new", 1).unwrap_err()));
    assert!(unknown(log.standing("new").unwrap_err()));
    // The rest of the ledger goes on.
    log.withdraw(&log.id().to_string(), "seat", "source")
        .unwrap();
    assert_eq!(log.pending_review().unwrap(), None);
}

#[test]
fn a_refusal_keeps_its_time_and_the_first_format_had_none() {
    use sha2::{Digest, Sha256};
    let dir = Temp::new();
    let log = Ledger::create(&dir.0).unwrap();
    let ends = [("never", None), ("later", Some(61_000))];
    for (key, retry_ms) in ends {
        log.begin(key, 1).unwrap();
        log.record(key, 1, Stage::Failed { retry_ms }).unwrap();
        // The same refusal once more does not move it.
        let again = Stage::Failed {
            retry_ms: Some(99_000),
        };
        log.record(key, 1, again).unwrap();
    }
    // As the version before wrote them.
    let old = psys_storage::large_files::Sha256(Sha256::digest("old").into());
    let proof = base16ct::lower::encode_string(b"post-7");
    let mut log = log;
    for (number, stage) in [
        (1, "dispatching".to_owned()),
        (1, "failed".into()),
        (2, "planned".into()),
        (2, "dispatching".into()),
        (2, "uncertain".into()),
        (3, "failed".into()),
    ] {
        log = append(&dir, &log, &format!("attempt\t1\t{old}\t{number}\t{stage}"));
    }
    let log = Ledger::open(&dir.0, log.checkpoint().unwrap()).unwrap();
    for (key, retry_ms) in ends {
        assert_eq!(
            log.standing(key).unwrap(),
            Some((1, Stage::Failed { retry_ms }))
        );
    }
    assert!(matches!(log.begin("never", 2), Err(Error::AlreadyStarted)));
    let again = log.dispatch::<()>("never", || panic!("sent after a final refusal"));
    assert!(matches!(again, Err(Error::AlreadyStarted)));
    let untimed = Stage::Failed { retry_ms: Some(0) };
    let all: Vec<_> = log.attempts("old").unwrap().into_iter().collect();
    let expected = [(1, untimed.clone()), (2, Stage::Uncertain), (3, untimed)];
    assert_eq!(all, expected);
    log.begin("old", 4).unwrap();
    let line = format!("attempt\t1\t{old}\t4\tdelivered\t{proof}");
    let log = append(&dir, &log, &line);
    let arrived = Stage::Delivered("post-7".into());
    assert_eq!(log.standing("old").unwrap(), Some((4, arrived)));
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

/// Where a crash or a full disk can stop an append, with and without a host checkpoint.
#[test]
fn an_append_that_was_cut_short_is_dropped_and_a_finished_one_is_kept() {
    for tracked in [false, true] {
        let (dir, host) = (Temp::new(), Temp::new());
        let checkpoint = host.0.join("checkpoint");
        let log = match tracked {
            true => Ledger::create_tracked(&dir.0, &checkpoint).unwrap(),
            false => Ledger::create(&dir.0).unwrap(),
        };
        let first = log.checkpoint().unwrap();
        let open = || match tracked {
            true => Ledger::open_tracked(&dir.0, &checkpoint),
            false => Ledger::open(&dir.0, first),
        };
        let (file, witness) = (dir.0.join("recovery.log"), dir.0.join("recovery.head"));
        let heads = |head: &[u8]| {
            fs::write(&witness, head).unwrap();
            if tracked {
                fs::write(&checkpoint, head).unwrap();
            }
        };
        log.begin("mail", 1).unwrap();
        let (before, old) = (fs::read(&file).unwrap(), fs::read(&witness).unwrap());
        log.record("mail", 1, AT_7).unwrap();
        let (after, new) = (fs::read(&file).unwrap(), fs::read(&witness).unwrap());

        for end in [before.len() + 1, before.len() + 70, after.len() - 1] {
            // Cut before anything confirmed the line, for a new and for a live program.
            for live in [false, true] {
                fs::write(&file, &before).unwrap();
                heads(&old);
                let running = open().unwrap();
                fs::write(&file, &after[..end]).unwrap();
                let log = if live { running } else { open().unwrap() };
                let standing = log.standing("mail").unwrap();
                assert_eq!(standing, Some((1, Stage::Dispatching)));
                assert_eq!(fs::read(&file).unwrap(), before);
                log.record("mail", 1, AT_7).unwrap();
                assert_eq!(fs::read(&file).unwrap(), after);
            }
            // The same cut in a line that had been confirmed is damage.
            fs::write(&file, &after[..end]).unwrap();
            heads(&new);
            assert!(matches!(open(), Err(Error::Ledger)));
            assert_eq!(fs::read(&file).unwrap(), &after[..end]);
        }

        // The line is whole, and the program ended before the heads moved.
        fs::write(&file, &after).unwrap();
        heads(&old);
        let log = open().unwrap();
        assert_eq!(log.standing("mail").unwrap(), Some((1, AT_7)));
        assert_eq!(fs::read(&witness).unwrap(), new);
        log.begin("mail", 2).unwrap();
        // Two behind is no interruption of one append.
        heads(&old);
        assert!(matches!(open(), Err(Error::Ledger)));
        assert_eq!(fs::read(&witness).unwrap(), old);
    }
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

#[test]
fn a_first_line_that_was_cut_short_is_written_again_and_nothing_else_is() {
    let made = Temp::new();
    Ledger::create(&made.0).unwrap();
    let header = fs::read(made.0.join("recovery.log")).unwrap();
    assert_eq!(fs::read_dir(&made.0).unwrap().count(), 2, "no leftovers");
    for end in [0, 1, 18, 19, 20, header.len() - 1] {
        let (dir, host) = (Temp::new(), Temp::new());
        let (file, checkpoint) = (dir.0.join("recovery.log"), host.0.join("checkpoint"));
        fs::write(&file, &header[..end]).unwrap();
        let log = Ledger::create_tracked(&dir.0, &checkpoint).unwrap();
        log.begin("mail", 1).unwrap();
        let log = Ledger::open_tracked(&dir.0, &checkpoint).unwrap();
        assert_eq!(log.standing("mail").unwrap(), Some((1, Stage::Dispatching)));
    }

    // Anything that an event or another program could have left stays as it is.
    let other = [&header[..19], b"not an id"].concat();
    let long = [&header[..], b"event"].concat();
    for (text, witness) in [
        (&other, false),
        (&long, false),
        (&header[..9].to_vec(), true),
    ] {
        let (dir, host) = (Temp::new(), Temp::new());
        let file = dir.0.join("recovery.log");
        fs::write(&file, text).unwrap();
        if witness {
            fs::write(dir.0.join("recovery.head"), [0; 32]).unwrap();
        }
        let made = Ledger::create_tracked(&dir.0, &host.0.join("checkpoint"));
        assert!(matches!(made, Err(Error::Ledger)), "{made:?}");
        assert_eq!(&fs::read(&file).unwrap(), text);
    }
    // A log that is there is never replaced by a new one.
    assert!(Ledger::create(&made.0).is_err());
    assert_eq!(fs::read(made.0.join("recovery.log")).unwrap(), header);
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
            let arrived = matches!(log.standing(&key), Ok(Some((1, Stage::Delivered(_)))));
            match done {
                Ok(Err(Error::AlreadyDelivered)) => assert!(arrived),
                Ok(Err(Error::AlreadyStarted)) => assert!(!arrived),
                other => panic!("{other:?}"),
            }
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
