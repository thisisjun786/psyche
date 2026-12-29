// SPDX-License-Identifier: AGPL-3.0-only
//! Crash probes for persistent commit seats on Unix.
#![cfg(unix)]

#[cfg(test)]
#[path = "../tests/support/late.rs"]
mod late;
mod process;
mod recovery;
mod visibility;

pub use recovery::{batch, commit, fence, race};
pub use visibility::{index, visible, withdrawal};

use psyche_outlets::{At, Json, Owner, commit::*, outlets::SourceRef, seat_test::Bench};
use std::path::Path;

const ENGINE: &str = "proof";

fn owner() -> Owner {
    Owner::new("test", "person", "agent").unwrap()
}

fn source(id: &str) -> SourceRef {
    SourceRef {
        id: id.into(),
        revision: 1,
    }
}

fn step(key: &str, basis: &[SourceRef]) -> Step {
    Step {
        engine: ENGINE.into(),
        owner: owner(),
        key: StepKey(key.into()),
        basis: basis.to_vec(),
        seen: None,
    }
}

fn note(text: &str, from: &[SourceRef]) -> Proposal {
    Proposal {
        kind: "note".into(),
        at: At(1),
        body: Json(format!("\"{text}\"")),
        made_from: from.to_vec(),
    }
}

fn start(b: &impl Bench) {
    b.block(b.seat().start(ENGINE)).unwrap();
}

fn claim(b: &impl Bench, step: Step, now: u64) -> Claimed {
    b.block(b.seat().claim(step, At(now), 100, 3)).unwrap()
}

fn acquire(b: &impl Bench, step: Step, now: u64) -> Claim {
    let Claimed::Yours(c) = claim(b, step, now) else {
        panic!("expected a free step")
    };
    c
}

fn submit(b: &impl Bench, c: Claim, proposal: Proposal) -> Result<u64, Refusal> {
    let numbers = write(b, c, vec![proposal])?;
    let [seq] = numbers.as_slice() else {
        panic!("expected a single receipt, got {numbers:?}");
    };
    Ok(*seq)
}

fn write(b: &impl Bench, c: Claim, proposals: Vec<Proposal>) -> Result<Vec<u64>, Refusal> {
    match b.block(b.seat().commit(c, proposals)).unwrap() {
        Committed::Written(n) => Ok(n),
        Committed::Refused(reason) => Err(reason),
        Committed::Already(_) => panic!("fresh claim was already committed"),
    }
}

fn rows(b: &impl Bench, after: u64) -> Vec<Record> {
    b.block(b.seat().read(ENGINE, &owner(), after, 100))
        .unwrap()
}

fn done(b: &impl Bench) -> Vec<StepKey> {
    b.block(b.seat().done(ENGINE, &owner(), 0, 100))
        .unwrap()
        .into_iter()
        .map(|(_, key)| key)
        .collect()
}

/// A disposable projection of one engine and owner. Persist progress with the data.
pub trait Index {
    /// Last indexed sequence, or zero when empty.
    fn cursor(&self) -> u64;
    /// Apply the records supplied by `Commit::read` after this cursor.
    fn follow(&mut self, after: u64, rows: &[Record]);
    /// Sequences in ascending order whose bodies contain the substring.
    fn search(&self, query: &str) -> Vec<u64>;
}
