// SPDX-License-Identifier: MIT
use super::*;
use process::Worker;

fn work() -> Step {
    step("once", &[])
}

fn payload() -> Proposal {
    note(&"x".repeat(128 * 1024), &[])
}

fn check_one(b: &impl Bench, proposal: Proposal) -> u64 {
    let records = rows(b, 0);
    assert_eq!(records.len(), 1, "missing or duplicate record");
    let row = &records[0];
    assert_eq!(row.engine, ENGINE);
    assert_eq!(row.owner, owner());
    assert_eq!(row.key, work().key);
    assert!(row.proposal == proposal, "incomplete proposal");
    assert_eq!(done(b), [work().key], "missing or duplicate completion");
    row.seq
}

/// Re-execute the calling test against a fresh seat for each kill.
pub fn commit<B: Bench>(open: impl Fn(&Path) -> B) {
    if let Some(dir) = process::child_dir() {
        let b = open(&dir);
        let c = acquire(&b, work(), 0);
        let body = payload();
        process::operation(|| submit(&b, c, body).unwrap().to_string());
    }
    process::sweep(
        "commit",
        |dir| start(&open(dir)),
        |dir, outcome, ()| {
            let b = open(dir);
            let present = !rows(&b, 0).is_empty();
            if matches!(outcome.phase.as_str(), "reported" | "returned") {
                assert!(present, "lost acknowledged step");
            }
            if outcome.phase == "before" {
                assert!(!present, "commit before invocation");
            }
            let seq = if present {
                let seq = check_one(&b, payload());
                if let Some(receipt) = outcome.receipt {
                    assert_eq!(receipt, seq.to_string());
                }
                assert_eq!(claim(&b, work(), 101), Claimed::Already);
                seq
            } else {
                assert!(done(&b).is_empty(), "completion without payload");
                submit(&b, acquire(&b, work(), 101), payload()).unwrap()
            };
            drop(b);
            let again = open(dir);
            assert_eq!(claim(&again, work(), 202), Claimed::Already);
            assert_eq!(check_one(&again, payload()), seq);
        },
    );
}

/// Replay the exact generation and fence issued to a dead holder.
pub fn fence<B: Bench>(open: impl Fn(&Path) -> B) {
    if let Some(dir) = process::child_dir() {
        let b = open(&dir);
        let c = acquire(&b, work(), 0);
        process::pause(&format!("{} {}", c.generation(), c.fence()));
    }
    let dir = tempfile::tempdir().unwrap();
    start(&open(dir.path()));
    let child = Worker::spawn(dir.path(), "claim");
    let event = child.event();
    child.kill();
    eprintln!("fence SIGKILL claimed=1");
    let (generation, fence) = event.split_once(' ').unwrap();
    let old = Claim::issue(work(), generation.parse().unwrap(), fence.parse().unwrap());
    let b = open(dir.path());
    let new = acquire(&b, work(), 101);
    assert_eq!(
        submit(&b, old, note("old", &[])),
        Err(Refusal::NotHeld),
        "accepted stale fence"
    );
    assert!(rows(&b, 0).is_empty() && done(&b).is_empty());
    let seq = submit(&b, new, note("new", &[])).unwrap();
    drop(b);
    assert_eq!(check_one(&open(dir.path()), note("new", &[])), seq);
}

/// Release two ready processes together and compare their receipts to storage.
pub fn race<B: Bench>(open: impl Fn(&Path) -> B) {
    if let Some(dir) = process::child_dir() {
        let b = open(&dir);
        process::barrier();
        match claim(&b, work(), 0) {
            Claimed::Yours(c) => {
                let seq = submit(&b, c, note("winner", &[])).unwrap();
                process::pause(&seq.to_string());
            }
            Claimed::Already | Claimed::Held(_) => process::pause("lost"),
            other => panic!("unexpected contender result {other:?}"),
        }
    }
    let dir = tempfile::tempdir().unwrap();
    start(&open(dir.path()));
    let mut pair = [(); 2].map(|_| Worker::spawn(dir.path(), "race"));
    for child in &pair {
        assert_eq!(child.event(), "ready");
    }
    for child in &mut pair {
        child.go();
    }
    let mut winners = vec![];
    for child in pair {
        let result = child.event();
        child.kill();
        if result != "lost" {
            winners.push(result.parse::<u64>().unwrap());
        }
    }
    eprintln!("race SIGKILL resolved=2 winners={winners:?}");
    assert_eq!(winners.len(), 1, "expected exactly one winner");
    assert_eq!(
        check_one(&open(dir.path()), note("winner", &[])),
        winners[0]
    );
}
