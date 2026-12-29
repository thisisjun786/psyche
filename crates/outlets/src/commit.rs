// SPDX-License-Identifier: AGPL-3.0-only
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

    /// Finish once through the host's commit operation. A definitive change
    /// refusal releases this fence and refunds the attempt. An uncertain
    /// write may have succeeded, so leave its lease and receipt alone.
    pub async fn commit_with<'a, S: Commit + ?Sized>(
        self,
        seat: &'a S,
        write: impl FnOnce(&'a S, Self) -> BoxFuture<'a, Result<Committed, Unsure>>,
    ) -> Result<Committed, Unsure> {
        let cleanup = Self::issue(self.step.clone(), self.generation, self.fence);
        let result = write(seat, self).await?;
        if matches!(result, Committed::Refused(Refusal::Changed)) {
            seat.release(cleanup).await?;
        }
        Ok(result)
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
/// What an engine or a plug may read from the seat. No method can claim,
/// commit, release or administer an engine, and a `dyn RecordReader` cannot be
/// turned back into a `dyn Commit`. A plug that only reads takes this.
///
/// ```compile_fail,E0599
/// # use psyche_outlets::commit::{Commit, RecordReader};
/// fn stop(reader: &dyn RecordReader) {
///     let _ = reader.stop("moirai");
/// }
/// ```
pub trait RecordReader: Send + Sync {
    /// Committed and still standing, in order. Never a withdrawn record or one made from a withdrawn source.
    fn read<'a>(
        &'a self,
        engine: &'a str,
        owner: &'a Owner,
        after: u64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<Record>, Unsure>>;
    /// Each finished step once, including empty and withdrawn steps, ordered by the last
    /// seat number it took, strictly after `after`. This is also the number compared with
    /// `Step::seen` for this engine and owner. Reading through it includes exactly the
    /// standing records of the steps seen. `next` finds its place
    /// with this and never with `read`: `read` hides what was withdrawn, and the same step would be chosen for ever.
    fn done<'a>(
        &'a self,
        engine: &'a str,
        owner: &'a Owner,
        after: u64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<(u64, StepKey)>, Unsure>>;
    /// Which of these no longer stand, at any revision. Before building a
    /// request the host checks user lines, copied tasks and sourced notes,
    /// including withdrawals made while the session was closed.
    fn fallen<'a>(
        &'a self,
        sources: &'a [SourceRef],
    ) -> BoxFuture<'a, Result<Vec<SourceRef>, Unsure>>;
    /// First withdrawals in order, strictly after `after`, up to `limit`. This independent
    /// sequence starts at one and includes outside sources and every fallen `record:<seq>`.
    /// Repeats and restarts preserve numbers. Revision zero denotes an unknown revision.
    fn fallen_since<'a>(
        &'a self,
        after: u64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<(u64, SourceRef)>, Unsure>>;
}
/// Unseen outside sources stand. Claims and commits register their revisions
/// atomically and advance them on a higher revision. Lower revisions are
/// `Changed`. Withdrawal is permanent even before first sight. Only the
/// seat creates `record:<seq>` sources, at revision 1.
pub trait Commit: RecordReader {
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
    /// generation, the fence, `seen`, the step's basis and every proposal's `made_from` at the stated revisions.
    /// Records take consecutive seat numbers in proposal order. An empty batch takes one
    /// number but returns `Written(vec![])`. A replay returns `Already` with the original numbers.
    fn commit<'a>(
        &'a self,
        claim: Claim,
        proposals: Vec<Proposal>,
    ) -> BoxFuture<'a, Result<Committed, Unsure>>;
    /// Stops an engine and raises its generation, so whatever is still running can no longer commit.
    fn stop<'a>(&'a self, engine: &'a str) -> BoxFuture<'a, Result<u64, Unsure>>;
    fn start<'a>(&'a self, engine: &'a str) -> BoxFuture<'a, Result<u64, Unsure>>;
}

/// A host binds a policy and an authenticated owner to a single seat.
/// This handle exposes neither the underlying seat nor engine administration.
pub struct Writer<'a, A> {
    seat: &'a dyn Commit,
    owner: &'a Owner,
    authority: A,
}

pub trait WriteAuthority {
    /// Check before a lease can register sources or consume a try.
    fn permits_step(&self, step: &Step) -> bool;
    /// Check the complete batch, including an empty completion.
    fn permits_batch(&self, step: &Step, proposals: &[Proposal]) -> bool;
}

impl<'a, A: WriteAuthority> Writer<'a, A> {
    pub fn new(seat: &'a dyn Commit, owner: &'a Owner, authority: A) -> Self {
        Self {
            seat,
            owner,
            authority,
        }
    }

    pub async fn claim(
        &self,
        step: Step,
        now: At,
        hold_ms: u64,
        max_tries: u8,
    ) -> Result<Claimed, Unsure> {
        if step.owner != *self.owner || !self.authority.permits_step(&step) {
            return Ok(Claimed::No(Refusal::NotAllowed));
        }
        self.seat.claim(step, now, hold_ms, max_tries).await
    }

    pub async fn commit(&self, claim: Claim, rows: Vec<Proposal>) -> Result<Committed, Unsure> {
        let step = claim.step();
        if step.owner != *self.owner || !self.authority.permits_step(step) {
            return Ok(Committed::Refused(Refusal::NotAllowed));
        }
        if !self.authority.permits_batch(step, &rows) {
            self.seat.release(claim).await?;
            return Ok(Committed::Refused(Refusal::NotAllowed));
        }
        claim
            .commit_with(self.seat, |seat, claim| seat.commit(claim, rows))
            .await
    }
}
