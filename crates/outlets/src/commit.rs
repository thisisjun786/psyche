// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The commit seat. Engines propose; only this writes. The core implements it.
use crate::{At, BoxFuture, Owner, outlets::SourceRef};

pub use psyche_types::{Committed, Proposal, Record, Refusal, Step, StepKey, Unsure};
/// The right to commit one step once. Not Clone. The seat checks it again: a type cannot reach another process.
#[derive(Debug, PartialEq, Eq)]
pub struct Claim {
    step: Step,
    generation: u64,
    fence: u64,
}
impl Claim {
    /// For a commit seat. An engine that makes one up is refused by the seat, because the fence is not known there.
    pub fn issue(step: Step, generation: u64, fence: u64) -> Self {
        Self {
            step,
            generation,
            fence,
        }
    }
    pub fn step(&self) -> &Step {
        &self.step
    }
    pub fn generation(&self) -> u64 {
        self.generation
    }
    pub fn fence(&self) -> u64 {
        self.fence
    }
}
#[derive(Debug, PartialEq, Eq)]
pub enum Claimed {
    Yours(Claim),
    /// Committed before. The driver goes on to the next step.
    Already,
    /// Someone else holds it until then.
    Held(At),
    /// It died or failed too often. The driver commits `give_up` with this claim.
    GiveUp(Claim),
    /// The engine is stopped, or a source was withdrawn or changed.
    No(Refusal),
}
/// Unseen outside sources stand. Claims and commits register their revisions
/// atomically and advance them on a higher revision. Lower revisions are
/// `Changed`. Withdrawal is permanent even before first sight. Only the
/// seat creates `record:<seq>` sources, at revision 1.
pub trait Commit: Send + Sync {
    /// Counts the try before any model is called, so an input that kills the process ends after `max_tries`.
    fn claim<'a>(
        &'a self,
        step: Step,
        now: At,
        hold_ms: u64,
        max_tries: u8,
    ) -> BoxFuture<'a, Result<Claimed, Unsure>>;
    /// Gives the step back without counting the try: it yielded to something urgent or was cancelled.
    fn release<'a>(&'a self, claim: Claim) -> BoxFuture<'a, Result<(), Unsure>>;
    /// All of it or nothing, in one write with the mark that the step is done. Checks again, in that same write: the
    /// generation, the fence, `seen`, and that every source of the step and the proposal is alive at that revision.
    fn commit<'a>(
        &'a self,
        claim: Claim,
        proposal: Proposal,
    ) -> BoxFuture<'a, Result<Committed, Unsure>>;
    /// Committed and still standing, in order. Never a withdrawn record or one made from a withdrawn source.
    fn read<'a>(
        &'a self,
        engine: &'a str,
        owner: &'a Owner,
        after: u64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<Record>, Unsure>>;
    /// Every step that is finished, also when its content was withdrawn, and nothing else about it. `next` finds its place
    /// with this and never with `read`: `read` hides what was withdrawn, and the same step would be chosen for ever.
    fn done<'a>(
        &'a self,
        engine: &'a str,
        owner: &'a Owner,
        after: u64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<(u64, StepKey)>, Unsure>>;
    /// Which of these no longer stand, at any revision. The host asks before it builds a request, with the sources of every
    /// note in the session, so a withdrawal also reaches a session that was closed when it happened.
    fn fallen<'a>(
        &'a self,
        sources: &'a [SourceRef],
    ) -> BoxFuture<'a, Result<Vec<SourceRef>, Unsure>>;
    /// Stops an engine and raises its generation, so whatever is still running can no longer commit.
    fn stop<'a>(&'a self, engine: &'a str) -> BoxFuture<'a, Result<u64, Unsure>>;
    fn start<'a>(&'a self, engine: &'a str) -> BoxFuture<'a, Result<u64, Unsure>>;
}
