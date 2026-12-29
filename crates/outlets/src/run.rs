// SPDX-License-Identifier: AGPL-3.0-only
//! What a caller asks of Icarus. One loop, told apart only by these settings.
use crate::{
    At, BoxFuture, Cancel, Json, Owner,
    commit::{Claim, Proposal, Step},
};

pub use psyche_types::{Asked, CallKind, CallProfile, Look, Runs};
pub use psyche_types::{Finished, Lane, Limits, Private, PrivateEnd, Shape, Urgency};
/// HYPOTHESIS. Who answers when the model looks: for Moirai the originals and its ledger, for Cradle the state of the
/// world. It may also look at a draft and say what is wrong with it ("these words are not in the source"). It commits nothing.
pub trait Looks: Send + Sync {
    fn look<'a>(
        &'a self,
        step: &'a Step,
        name: &'a str,
        args: &'a Json,
        cx: &'a crate::outlets::Cx,
    ) -> BoxFuture<'a, Result<String, WorkerError>>;
}
/// The part of Icarus an engine is given. It cannot reach a model in any other way.
pub trait Host: Send + Sync {
    /// `looks` answers the tools of `run.looks`. Without it a run that has some is refused.
    fn private<'a>(
        &'a self,
        run: Private,
        looks: Option<(&'a Step, &'a dyn Looks)>,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Finished>;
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
    /// When to ask again if nothing else wakes this worker. None means only when woken.
    fn wake_at<'a>(
        &'a self,
        _owner: &'a Owner,
        _now: At,
    ) -> BoxFuture<'a, Result<Option<At>, WorkerError>> {
        Box::pin(async { Ok(None) })
    }
    /// HYPOTHESIS. Who answers the looks of its runs. None is a worker that only asks.
    fn looks(&self) -> Option<&dyn Looks> {
        None
    }
    /// Turns the answers in run order into proposals. `asked` holds what was really sent, so a quote is checked against the
    /// very text the model saw. It checks everything that needs no store; it writes nothing.
    fn read(&self, step: &Step, asked: &[Asked<'_>]) -> Result<Vec<Proposal>, WorkerError>;
    /// The same question with less in it, after `TooLong`. The driver asks once per claim. A message is kept whole with its
    /// number or left out whole, so a quote can still be checked. `None`: it cannot be made shorter, and it is given up.
    fn shorter(&self, step: &Step, asked: &Private) -> Option<Private>;
    /// What to commit when the model gave no usable answer for good, so that one bad source does not hold the next.
    fn give_up(&self, step: &Step) -> Vec<Proposal>;
}
/// `Ready` needs no model: a long gap is closed with one of these.
pub enum Todo {
    Ask(Step, Runs),
    Ready(Step, Vec<Proposal>),
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerError(pub String);
/// A claimed step in the driver's hands.
pub struct Held {
    pub claim: Claim,
    pub todo: Todo,
}
