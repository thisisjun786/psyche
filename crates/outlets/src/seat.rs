// SPDX-License-Identifier: AGPL-3.0-only
//! What the driver and a live session need from a seat beyond `Commit`.
//! A storage adapter implements these without depending on a runtime.
use crate::{
    BoxFuture, Owner,
    commit::{Claim, Commit, Committed, Proposal, StepKey, Unsure},
    outlets::SourceRef,
};

pub mod contents;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Disposition {
    Answer,
    GiveUp,
    Ready,
}

/// Commit and update the consecutive give-up count under the same fence.
/// Only newly written steps count. The third give-up still commits.
pub trait DriverSeat: Commit {
    /// Recheck a claim before sending a shortened request. Seats that can
    /// inspect the live fence should also reject a stop followed by a start.
    fn retry_allowed<'a>(&'a self, claim: &'a Claim) -> BoxFuture<'a, Result<bool, Unsure>> {
        Box::pin(async move {
            let step = claim.step();
            Ok(self.halted(&step.engine, &step.owner).await?.is_none())
        })
    }

    fn halted<'a>(
        &'a self,
        engine: &'a str,
        owner: &'a Owner,
    ) -> BoxFuture<'a, Result<Option<[StepKey; 3]>, Unsure>>;
    /// How many steps in a row the engine gave up on, for a status view.
    fn give_ups<'a>(
        &'a self,
        engine: &'a str,
        owner: &'a Owner,
    ) -> BoxFuture<'a, Result<u32, Unsure>>;
    fn resume<'a>(&'a self, engine: &'a str, owner: &'a Owner)
    -> BoxFuture<'a, Result<(), Unsure>>;
    /// Apply the disposition once for the entire step, even for an empty batch.
    fn finish_step(
        &self,
        claim: Claim,
        proposals: Vec<Proposal>,
        disposition: Disposition,
    ) -> BoxFuture<'_, Result<Committed, Unsure>>;
}

/// Withdrawal belongs to the host. Engines never receive this.
pub trait SessionSeat: Commit {
    /// Idempotent across restarts. This covers every revision of the ID.
    fn withdraw_source<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<(), Unsure>>;
}

/// A completed key can return `Already` before a claim checks its source
/// revision. The host checks and registers the line even when it replays an act.
pub trait SourceSeat: Commit {
    fn register_source<'a>(&'a self, source: &'a SourceRef) -> BoxFuture<'a, Result<(), Unsure>>;
}
