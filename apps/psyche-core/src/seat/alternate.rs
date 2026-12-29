// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Exercise the tool and driver boundaries without exposing withdrawal or file methods.
use super::*;
use psyche_outlets::{BoxFuture, commit::*};
use psyche_runtime::drive::Disposition;
use psyche_types::{At, Owner};

pub(crate) fn open(path: PathBuf) -> impl MemorySeat + DriverSeat {
    Alternate(super::open(path).unwrap())
}

struct Alternate<S>(S);

impl<S: MemorySeat> MemorySeat for Alternate<S> {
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
