// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use process::Worker;

fn work() -> Step {
    step("once", &[])
}

fn payload() -> Vec<Proposal> {
    vec![note(&"x".repeat(128 * 1024), &[])]
}

fn check_records(b: &impl Bench, proposals: &[Proposal]) -> Vec<u64> {
    let records = rows(b, 0);
    assert!(!records.is_empty(), "lost acknowledged step");
    assert_eq!(records.len(), proposals.len(), "partial or duplicate batch");
    for (row, proposal) in records.iter().zip(proposals) {
        assert_eq!(row.engine, ENGINE);
        assert_eq!(row.owner, owner());
        assert_eq!(row.key, work().key);
        assert!(
            &row.proposal == proposal,
            "incomplete or reordered proposal"
        );
    }
    let ids: Vec<_> = records.iter().map(|row| row.seq).collect();
    assert!(ids.windows(2).all(|w| w[0].checked_add(1) == Some(w[1])));
    assert_eq!(done(b), [work().key], "missing or duplicate completion");
    assert_eq!(
        b.block(b.seat().done(ENGINE, &owner(), 0, 1)).unwrap()[0].0,
        *ids.last().unwrap()
    );
    ids
}

/// Re-execute the calling test against a fresh seat for each kill.
pub fn commit<B: Bench>(open: impl Fn(&Path) -> B) {
    recover(open, "commit", payload);
}

/// A step with distinct records must publish all of them and one completion.
pub fn batch<B: Bench>(open: impl Fn(&Path) -> B) {
    recover(open, "batch", batch_payload);
}

pub(super) fn batch_payload() -> Vec<Proposal> {
    ["first", "middle", "last"]
        .map(|key| note(&format!("{key} {}", "z".repeat(65536)), &[source(key)]))
        .into()
}

fn recover<B: Bench>(open: impl Fn(&Path) -> B, name: &str, proposals: fn() -> Vec<Proposal>) {
    if let Some(dir) = process::child_dir() {
        let b = open(&dir);
        let c = acquire(&b, work(), 0);
        let body = proposals();
        process::operation(|| format!("{:?}", write(&b, c, body).unwrap()));
    }
    process::sweep(
        name,
        |dir| start(&open(dir)),
        |dir, outcome, ()| {
            let b = open(dir);
            let mut expected = proposals();
            let seq = settle(&b, outcome, &mut expected);
            drop(b);
            let again = open(dir);
            assert_eq!(claim(&again, work(), 202), Claimed::Already);
            assert_eq!(check_records(&again, &expected), seq);
        },
    );
}

pub(super) fn settle(
    b: &impl Bench,
    outcome: process::Outcome,
    proposals: &mut [Proposal],
) -> Vec<u64> {
    if matches!(outcome.phase.as_str(), "reported" | "returned") {
        let seq = check_records(b, proposals);
        if let Some(receipt) = outcome.receipt {
            assert_eq!(receipt, format!("{seq:?}"));
        }
        assert_eq!(claim(b, work(), 101), Claimed::Already);
        return seq;
    }

    // A server can still be finishing the dead client's request. Only
    // the new claim settles which writer owns the step.
    match claim(b, work(), 101) {
        Claimed::Already => {
            assert_ne!(outcome.phase, "before", "commit before invocation");
            check_records(b, proposals)
        }
        Claimed::Yours(c) => {
            assert!(
                rows(b, 0).is_empty() && done(b).is_empty(),
                "publication after reclaim"
            );
            // Distinguish a late overwrite from the retry even if both
            // writers would otherwise produce byte-identical records.
            for proposal in proposals.iter_mut() {
                proposal.at = At(101);
            }
            write(b, c, proposals.to_vec()).unwrap()
        }
        other => panic!("unexpected claim after expiry: {other:?}"),
    }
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
    assert_eq!(check_records(&open(dir.path()), &[note("new", &[])]), [seq]);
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
        check_records(&open(dir.path()), &[note("winner", &[])]),
        winners
    );
}
