// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What a caller asks of Icarus. One loop, told apart only by these settings.
use crate::{
    At, BoxFuture, Cancel, Json, Owner,
    commit::{Claim, Proposal, Step},
};

pub use psyche_types::{Finished, Lane, Limits, Private, PrivateEnd, Shape, Urgency};
/// The part of Icarus an engine is given. It cannot reach a model in any other way.
pub trait Host: Send + Sync {
    fn private<'a>(&'a self, run: Private, cancel: &'a Cancel) -> BoxFuture<'a, Finished>;
}

/// An engine that works by itself, one step at a time (Moirai's reading, Cradle's world).
/// The driver, not the engine, does: next -> claim -> run -> read -> commit. So no engine can skip a claim.
pub trait Worker: Send + Sync {
    fn name(&self) -> &str;
    /// The next step, seen from what is committed. At most one, whatever time has passed: missed ones do not pile up.
    fn next<'a>(
        &'a self,
        owner: &'a Owner,
        now: At,
    ) -> BoxFuture<'a, Result<Option<Todo>, WorkerError>>;
    /// Turns the answer into one proposal. `asked` is the run that was really sent, so a quote is checked against the
    /// very text the model saw. It checks everything that needs no store; it writes nothing.
    fn read(&self, step: &Step, asked: &Private, answer: &Json) -> Result<Proposal, WorkerError>;
    /// The same question with less in it, after `TooLong`. The driver asks once per claim. A message is kept whole with its
    /// number or left out whole, so a quote can still be checked. `None`: it cannot be made shorter, and it is given up.
    fn shorter(&self, step: &Step, asked: &Private) -> Option<Private>;
    /// What to commit when the model gave no usable answer for good, so that one bad source does not hold the next.
    fn give_up(&self, step: &Step) -> Proposal;
}
/// `Ready` needs no model: a long gap is closed with one of these.
pub enum Todo {
    Ask(Step, Box<Private>),
    Ready(Step, Proposal),
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerError(pub String);
/// A claimed step in the driver's hands.
pub struct Held {
    pub claim: Claim,
    pub todo: Todo,
}
