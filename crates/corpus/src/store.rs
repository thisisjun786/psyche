// SPDX-License-Identifier: AGPL-3.0-only
use psys_outlets::{
    At, BoxFuture,
    corpus::{Observation, Signal},
};

/// What goes in together or not at all.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Batch {
    pub observations: Vec<Observation>,
    pub signals: Vec<Signal>,
}

impl Batch {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.observations.is_empty() && self.signals.is_empty()
    }

    /// How many steps and signals it holds.
    #[must_use]
    pub fn len(&self) -> usize {
        let steps = self.observations.iter().map(|seen| seen.steps.len());
        steps.sum::<usize>() + self.signals.len()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Kept {
    pub added: u64,
    /// Was there already. Sending something again is always safe.
    pub known: u64,
    /// The same address came with other contents. The first ones stay.
    pub differs: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fault {
    /// Try again later.
    Unavailable(String),
    /// This will never go in. The rest still can.
    Refused(String),
}

/// How far a stream was recorded, and when that was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reached {
    pub position: u64,
    pub recorded: At,
}

/// Takes rows and never gives one back.
pub trait Store: Send + Sync {
    fn keep<'a>(&'a self, batch: &'a Batch) -> BoxFuture<'a, Result<Kept, Fault>>;
    fn reached<'a>(&'a self, stream: &'a str) -> BoxFuture<'a, Result<Option<Reached>, Fault>>;
}
