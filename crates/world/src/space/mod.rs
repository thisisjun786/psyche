// SPDX-License-Identifier: AGPL-3.0-only
//! Many small spaces under one thin kernel. A core attaches the ones it needs. Each has its own
//! settings, its own switch and its own stream of records in the seat, so that neither a stop
//! nor a withdrawal nor a slow answer in one reaches another.
//!
//! A space only proposes. It asks without tools, so nothing here runs one. Times come from the
//! core's scheduler, fixed procedures from Themis, and goals, permission and the final word
//! stay with the core. Nobody votes: what counts is the evidence behind a point.
mod alone;
mod ask;
pub mod board;
mod observe;
pub mod research;
mod room;
#[cfg(test)]
mod tests;

pub use alone::{alone, read_alone};
pub use observe::{Look, Observer, Sight, Surroundings};
/// Every record of a space carries whether it counts as real, and a real one lets whatever
/// was made from a withdrawn source go too. The ledger has the same two words for both.
pub use psys_outlets::canon::{Reality, Withdrawal};
pub use room::{
    Advice, Agenda, Dispute, End, Evidence, Floor, Matter, Minute, Minutes, Opening, Point, Room,
    check,
};

use crate::schedule::valid_id;
use psys_outlets::{
    At, BoxFuture, Owner,
    commit::{Proposal, Record, Step},
    run::{Asked, Looks, Private, Todo, Worker, WorkerError},
};
use serde_json::{Value, json};

/// How a space moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Protocol {
    /// Notices that something changed. By itself it never asks a model. With a
    /// [`board::Board`] it gathers what changed, and only a change asks one.
    Observe,
    /// Everyone answers alone from their own evidence, then the evidence is compared.
    BlindRound,
    /// One speaks after another, for at most this many turns.
    Turns { limit: u32 },
    /// Everyone drafts alone, hears what the others say about the draft and revises it alone.
    DraftCritiqueRevise,
}

/// What becomes of a matter that came due while nobody was running.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Missed {
    /// It is still taken up, in order.
    CatchUp,
    /// Of all whose time has passed, only the newest is, however long ago that was.
    Once,
    /// None later than this is.
    Skip { after_ms: u64 },
}

/// One space as the core declares it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Space {
    id: String,
    reality: Reality,
    protocol: Protocol,
    withdrawal: Withdrawal,
    missed: Missed,
}

impl Space {
    /// `reality` is settled here for good. A real space lets deleted sources take their
    /// summaries along, a fictional one keeps its events.
    ///
    /// # Errors
    /// Refuses an identifier that could not stand in a step key, or a dialogue without turns.
    pub fn new(id: &str, reality: Reality, protocol: Protocol) -> Result<Self, WorkerError> {
        if !valid_id(id) {
            return Err(WorkerError("invalid space id".into()));
        }
        if protocol == (Protocol::Turns { limit: 0 }) {
            return Err(WorkerError("a dialogue needs a turn".into()));
        }
        Ok(Self {
            id: id.into(),
            reality,
            protocol,
            withdrawal: match reality {
                Reality::Real => Withdrawal::RemoveDerived,
                Reality::Fiction => Withdrawal::Keep,
            },
            missed: Missed::CatchUp,
        })
    }

    /// A creative room can be fictional and still let drafts follow their sources.
    ///
    /// # Errors
    /// A summary of real work never outlives what it was made from.
    pub fn with_withdrawal(self, withdrawal: Withdrawal) -> Result<Self, WorkerError> {
        if (self.reality, withdrawal) == (Reality::Real, Withdrawal::Keep) {
            return Err(WorkerError(
                "a real space cannot keep what a deleted source made".into(),
            ));
        }
        Ok(Self { withdrawal, ..self })
    }

    #[must_use]
    pub fn with_missed(self, missed: Missed) -> Self {
        Self { missed, ..self }
    }

    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn reality(&self) -> Reality {
        self.reality
    }
    pub fn protocol(&self) -> Protocol {
        self.protocol
    }
    pub fn withdrawal(&self) -> Withdrawal {
        self.withdrawal
    }
    pub fn missed(&self) -> Missed {
        self.missed
    }

    /// The name of a room's worker, which names its stream in the seat too.
    pub fn engine(&self) -> String {
        format!("space/{}", self.id)
    }
}

/// The spaces of one core. It only holds them apart. Each runs as a worker of its own.
#[derive(Default)]
pub struct Kernel {
    spaces: Vec<(Attached, bool)>,
}

/// One space with the worker that moves it.
pub struct Attached {
    space: Space,
    owner: Owner,
    worker: Box<dyn Worker>,
}

impl Attached {
    pub fn space(&self) -> &Space {
        &self.space
    }
    pub fn owner(&self) -> &Owner {
        &self.owner
    }
}

impl Kernel {
    /// Attaches a space, switched on or off. `worker` is a [`Room`], an [`Observer`], a
    /// [`board::Board`] or a village.
    ///
    /// # Errors
    /// Refuses two spaces that would share an id or a stream, a village that calls itself real
    /// and a worker that was made for another space.
    pub fn attach(
        &mut self,
        space: Space,
        on: bool,
        owner: Owner,
        worker: impl Worker + 'static,
    ) -> Result<(), WorkerError> {
        if worker.name() == "world" {
            if space.reality != Reality::Fiction {
                return Err(WorkerError("a village is always fiction".into()));
            }
        } else if worker.name() != space.engine() {
            return Err(WorkerError("the worker of another space".into()));
        }
        let taken = |(other, _): &(Attached, bool)| {
            other.space.id == space.id
                || (other.worker.name(), &other.owner) == (worker.name(), &owner)
        };
        if self.spaces.iter().any(taken) {
            return Err(WorkerError("two spaces share an id or a stream".into()));
        }
        let worker = Box::new(worker);
        let attached = Attached {
            space,
            owner,
            worker,
        };
        self.spaces.push((attached, on));
        Ok(())
    }

    /// Turns one space on or off and touches no other.
    ///
    /// # Errors
    /// Refuses an unknown space.
    pub fn switch(&mut self, id: &str, on: bool) -> Result<(), WorkerError> {
        let space = self.spaces.iter_mut().find(|(s, _)| s.space.id == id);
        let (_, switch) = space.ok_or_else(|| WorkerError("unknown space".into()))?;
        *switch = on;
        Ok(())
    }

    /// The spaces that are on, each to be driven by itself. One that is off does nothing.
    pub fn running(self) -> impl Iterator<Item = Attached> {
        let on = |(space, on)| Option::filter(Some(space), |_| on);
        self.spaces.into_iter().filter_map(on)
    }
}

impl Worker for Attached {
    fn name(&self) -> &str {
        self.worker.name()
    }
    fn next<'a>(
        &'a self,
        owner: &'a Owner,
        now: At,
    ) -> BoxFuture<'a, Result<Option<Todo>, WorkerError>> {
        self.worker.next(owner, now)
    }
    fn wake_at<'a>(
        &'a self,
        owner: &'a Owner,
        now: At,
    ) -> BoxFuture<'a, Result<Option<At>, WorkerError>> {
        self.worker.wake_at(owner, now)
    }
    fn looks(&self) -> Option<&dyn Looks> {
        self.worker.looks()
    }
    fn read(&self, step: &Step, asked: &[Asked<'_>]) -> Result<Vec<Proposal>, WorkerError> {
        self.worker.read(step, asked)
    }
    fn shorter(&self, step: &Step, asked: &Private) -> Option<Private> {
        self.worker.shorter(step, asked)
    }
    fn give_up(&self, step: &Step) -> Vec<Proposal> {
        self.worker.give_up(step)
    }
}

/// The body of a space's record. A space that was made as fiction is never read as real, nor
/// the reverse.
fn body(space: &Space, record: &Record) -> Result<Value, WorkerError> {
    let broken = |why: &str| WorkerError(format!("record {}: {why}", record.seq));
    let body: Value =
        serde_json::from_str(&record.proposal.body.0).map_err(|_| broken("unreadable"))?;
    if body["v"] != 1 {
        return Err(broken("unknown version"));
    }
    if body["reality"] != json!(space.reality) {
        return Err(WorkerError(
            "the reality of a space is settled when it is made".into(),
        ));
    }
    Ok(body)
}
