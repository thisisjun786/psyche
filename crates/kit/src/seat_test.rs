// SPDX-License-Identifier: AGPL-3.0-only
//! A seat for tests that suspends where a database would. It exposes neither
//! withdrawal nor any file method, so a caller cannot depend on one.
use psys_outlets::{
    BoxFuture,
    commit::*,
    seat::{Disposition, DriverSeat, SourceSeat},
};
use psys_types::{At, Owner, SourceRef};

pub struct Alternate<S>(pub S);

impl<S: SourceSeat> SourceSeat for Alternate<S> {
    fn register_source<'a>(&'a self, source: &'a SourceRef) -> BoxFuture<'a, Result<(), Unsure>> {
        Box::pin(async move {
            tokio::task::yield_now().await;
            self.0.register_source(source).await
        })
    }
}

impl<S: Commit> RecordReader for Alternate<S> {
    fn read<'a>(
        &'a self,
        engine: &'a str,
        owner: &'a Owner,
        after: u64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<Record>, Unsure>> {
        self.0.read(engine, owner, after, limit)
    }

    fn done<'a>(
        &'a self,
        engine: &'a str,
        owner: &'a Owner,
        after: u64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<(u64, StepKey)>, Unsure>> {
        self.0.done(engine, owner, after, limit)
    }

    fn fallen<'a>(
        &'a self,
        sources: &'a [SourceRef],
    ) -> BoxFuture<'a, Result<Vec<SourceRef>, Unsure>> {
        self.0.fallen(sources)
    }

    fn fallen_since(
        &self,
        after: u64,
        limit: usize,
    ) -> BoxFuture<'_, Result<Vec<(u64, SourceRef)>, Unsure>> {
        self.0.fallen_since(after, limit)
    }
}

impl<S: Commit> Commit for Alternate<S> {
    fn claim(
        &self,
        step: Step,
        now: At,
        hold: u64,
        tries: u8,
    ) -> BoxFuture<'_, Result<Claimed, Unsure>> {
        self.0.claim(step, now, hold, tries)
    }

    fn release(&self, claim: Claim) -> BoxFuture<'_, Result<(), Unsure>> {
        self.0.release(claim)
    }

    fn commit(
        &self,
        claim: Claim,
        proposals: Vec<Proposal>,
    ) -> BoxFuture<'_, Result<Committed, Unsure>> {
        self.0.commit(claim, proposals)
    }

    fn stop<'a>(&'a self, engine: &'a str) -> BoxFuture<'a, Result<u64, Unsure>> {
        self.0.stop(engine)
    }

    fn start<'a>(&'a self, engine: &'a str) -> BoxFuture<'a, Result<u64, Unsure>> {
        self.0.start(engine)
    }
}

impl<S: DriverSeat> DriverSeat for Alternate<S> {
    fn retry_allowed<'a>(&'a self, claim: &'a Claim) -> BoxFuture<'a, Result<bool, Unsure>> {
        self.0.retry_allowed(claim)
    }

    fn halted<'a>(
        &'a self,
        engine: &'a str,
        owner: &'a Owner,
    ) -> BoxFuture<'a, Result<Option<[StepKey; 3]>, Unsure>> {
        self.0.halted(engine, owner)
    }

    fn give_ups<'a>(
        &'a self,
        engine: &'a str,
        owner: &'a Owner,
    ) -> BoxFuture<'a, Result<u32, Unsure>> {
        self.0.give_ups(engine, owner)
    }

    fn resume<'a>(
        &'a self,
        engine: &'a str,
        owner: &'a Owner,
    ) -> BoxFuture<'a, Result<(), Unsure>> {
        self.0.resume(engine, owner)
    }

    fn finish_step(
        &self,
        claim: Claim,
        proposals: Vec<Proposal>,
        disposition: Disposition,
    ) -> BoxFuture<'_, Result<Committed, Unsure>> {
        self.0.finish_step(claim, proposals, disposition)
    }
}
