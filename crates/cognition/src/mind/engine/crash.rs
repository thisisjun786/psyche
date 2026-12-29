// SPDX-License-Identifier: AGPL-3.0-only
//! Replay the public Worker protocol against a fresh view after losing a driver.
mod fixture;
mod joint;
mod lazy;
mod peer;
mod process;
mod seat {
    include!("../../moirai/seat.rs");
}
mod progress;
mod width;
mod withdrawal;

use super::{Engine, NAME, kind};
use psyche_outlets::{
    At, Owner,
    commit::{Claimed, Commit, Committed, Record, RecordReader, StepKey, Unsure},
    run::{Asked, Todo, Worker},
    seat_test::block,
};
// The shared seat calls super::crash::pause inside commit.
use self::process::{self as crash, Scratch};
use seat::Seat;
use serde::{Deserialize, Serialize};
use std::{panic, path::Path, sync::Arc};

const NOW: At = At(1000);
const HOLD: u64 = 100;

fn owner() -> Owner {
    Owner::new("app", "Nia", "agent").unwrap()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Boundary {
    Selected,
    Claimed,
    Answered,
    Proposed,
    Staged,
    Published,
    Received,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
enum Cut {
    None,
    Simulate(usize, Boundary),
    Kill(usize, Boundary),
    Contend,
}

impl Cut {
    fn commit_seat(self, dir: &Path, index: usize) -> Seat {
        let mut seat = Seat::open(dir);
        match self {
            Self::Simulate(i, Boundary::Staged) | Self::Kill(i, Boundary::Staged) if i == index => {
                seat.pause_before_publish()
            }
            Self::Simulate(i, Boundary::Published) | Self::Kill(i, Boundary::Published)
                if i == index =>
            {
                seat.pause_after_commit = true
            }
            Self::None | Self::Simulate(..) | Self::Kill(..) | Self::Contend => {}
        }
        seat
    }

    fn hit(self, index: usize, phase: Boundary) {
        match self {
            Self::Simulate(i, p) if (i, p) == (index, phase) => {
                panic::resume_unwind(Box::new(Interrupted))
            }
            Self::Kill(i, p) if (i, p) == (index, phase) => {
                process::pause_step(index);
                panic!("driver survived kill at {self:?}");
            }
            Self::Contend if phase == Boundary::Claimed => process::pause_step(index),
            Self::None | Self::Simulate(..) | Self::Kill(..) | Self::Contend => {}
        }
    }
}

// Catch only this sentinel. All other panics must fail the test.
struct Interrupted;

#[derive(Debug, PartialEq, Eq)]
struct Snapshot {
    done: Vec<(u64, StepKey)>,
    rows: Vec<Record>,
}

fn snapshot(seat: &Seat) -> Snapshot {
    Snapshot {
        done: block(seat.done(NAME, &owner(), 0, usize::MAX)).unwrap(),
        rows: block(seat.read(NAME, &owner(), 0, usize::MAX)).unwrap(),
    }
}

// Advance the lease clock on recovery, keeping the time of the model's
// observations fixed so even the proposal timestamps must compare equal.
fn drive(dir: &Path, cut: Cut, lease_time: At) -> Result<Vec<Snapshot>, Unsure> {
    let seat = Arc::new(Seat::open(dir));
    block(seat.start(NAME))?;
    let worker = fixture::engine(seat.clone());
    let mut history = vec![snapshot(&seat)];
    while let Some(todo) = block(worker.next(&owner(), NOW)).unwrap() {
        let before = history.last().unwrap();
        let index = before.done.len();
        let step = match &todo {
            Todo::Ask(step, _) | Todo::Ready(step, _) => step.clone(),
        };
        assert!(index < 16, "worker did not settle");
        assert!(
            !before.done.iter().any(|(_, key)| key == &step.key),
            "selected settled step {:?}",
            step.key
        );
        cut.hit(index, Boundary::Selected);
        let claim = match block(seat.claim(step.clone(), lease_time, HOLD, 3))? {
            Claimed::Yours(claim) => claim,
            other => panic!("claim {:?}: {other:?}", step.key),
        };
        cut.hit(index, Boundary::Claimed);
        let proposals = match todo {
            Todo::Ready(_, ready) => ready,
            Todo::Ask(_, runs) => {
                let answers: Vec<_> = runs.iter().map(fixture::answer).collect();
                cut.hit(index, Boundary::Answered);
                let asked: Vec<_> = runs
                    .iter()
                    .zip(&answers)
                    .map(|(run, answer)| Asked { run, answer })
                    .collect();
                worker.read(&step, &asked).unwrap()
            }
        };
        cut.hit(index, Boundary::Proposed);
        let writer = cut.commit_seat(dir, index);
        let receipt = block(writer.commit(claim, proposals))?;
        cut.hit(index, Boundary::Received);
        let after = snapshot(&seat);
        assert_eq!(after.done.len(), index + 1);
        assert_eq!(after.done[index].1, step.key);
        let ids = after.rows[before.rows.len()..]
            .iter()
            .map(|row| row.seq)
            .collect();
        assert_eq!(receipt, Committed::Written(ids));
        history.push(after);
    }
    Ok(history)
}

fn uninterrupted() -> Vec<Snapshot> {
    let scratch = Scratch::new();
    let history = drive(&scratch.0, Cut::None, NOW).unwrap();
    let last = history.last().unwrap();
    let steps: Vec<_> = last
        .done
        .iter()
        .map(|(_, key)| key.0.split('/').next().unwrap())
        .collect();
    assert_eq!(steps, ["form", "think", "think", "turn"]);
    assert_eq!(
        last.rows
            .iter()
            .filter(|r| r.proposal.kind == kind::CLAIM)
            .count(),
        4
    );
    assert!(
        !history[1]
            .rows
            .iter()
            .any(|r| r.proposal.kind == kind::DOUBT)
    );
    assert_eq!(history[3].rows, last.rows);
    history
}

fn recover_each(make_cut: fn(usize, Boundary) -> Cut) {
    use Boundary::*;
    let expected = uninterrupted();
    for index in 0..expected.len() - 1 {
        for phase in [
            Selected, Claimed, Answered, Proposed, Staged, Published, Received,
        ] {
            if phase == Answered && expected[index + 1].done[index].1.0.starts_with("turn/") {
                continue;
            }
            let scratch = Scratch::new();
            let dir = &scratch.0;
            let cut = make_cut(index, phase);
            match cut {
                Cut::Kill(..) => process::kill(dir, cut, index),
                Cut::Simulate(..) => match panic::catch_unwind(|| drive(dir, cut, NOW)) {
                    Err(payload) if payload.is::<Interrupted>() => {}
                    Err(payload) => panic::resume_unwind(payload),
                    Ok(result) => panic!("missed {cut:?}: {result:?}"),
                },
                Cut::None | Cut::Contend => unreachable!(),
            }
            let completed = index + usize::from(matches!(phase, Published | Received));
            // Inspect before reopening for writes. Recovery must not repair a torn batch.
            assert_eq!(snapshot(&Seat::open(dir)), expected[completed], "{cut:?}");
            let resumed = drive(dir, Cut::None, At(NOW.0 + HOLD + 1)).unwrap();
            assert_eq!(resumed, expected[completed..], "{cut:?}");
        }
    }
}

#[test]
fn dropping_driver_at_each_boundary_preserves_records_and_settled_questions() {
    recover_each(Cut::Simulate);
}

#[test]
fn killing_process_at_each_boundary_preserves_records_and_settled_questions() {
    recover_each(Cut::Kill);
}
