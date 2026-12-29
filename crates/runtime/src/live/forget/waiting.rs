// SPDX-License-Identifier: AGPL-3.0-only
//! Another process can hold engine storage while it withdraws a message.
//! A turn that needs the outcome waits for it, says so and still hears a stop.
use super::*;
use psyche_outlets::commit::{
    Claim, Claimed, Committed, Proposal, Record, RecordReader, Step, StepKey,
};
use psyche_types::{At, Owner};
use std::time::Duration;

const QUIET: Duration = Duration::from_millis(250);

/// The writer's view of the seat. Only the two withdrawal checks give way
/// to a stop, because dropping them cannot leave a write in doubt.
pub(in crate::live) struct Storage {
    seat: Arc<dyn SessionSeat>,
    stop: Cancel,
    notice: Option<Arc<dyn Fn() + Send + Sync>>,
}

/// The error of a check given up for a stop.
pub(in crate::live) fn stopped() -> Error {
    crate::host::session::Error::Cancelled.into()
}

impl Driver {
    pub(in crate::live) fn storage(&self, stop: Cancel) -> Option<Storage> {
        let seat = self.app.parts.seat.clone()?;
        // Nobody can read the events of a session that is still opening.
        let notice = if self.published == u64::MAX {
            let notice = self.app.parts.opening_waits.clone();
            notice.filter(|_| !self.app.child)
        } else {
            let (feed, run) = (self.feed.clone(), self.session.run());
            Some(Arc::new(move || feed.transient(run, EventKind::WaitingForStorage)) as _)
        };
        Some(Storage { seat, stop, notice })
    }
}

impl Storage {
    async fn check<T>(&self, mut read: BoxFuture<'_, Result<T, Unsure>>) -> Result<T, Unsure> {
        let quiet = tokio::time::sleep(QUIET);
        tokio::pin!(quiet);
        let mut said = false;
        loop {
            tokio::select! {
                biased;
                result = &mut read => return result,
                _ = self.stop.cancelled() => return Err(Unsure("stopped while waiting".into())),
                _ = &mut quiet, if !said => {
                    said = true;
                    if let Some(notice) = &self.notice {
                        notice();
                    }
                }
            }
        }
    }

    /// A check given up for a stop says nothing about the health of storage.
    pub(in crate::live) fn cause(&self, error: Error) -> Error {
        if self.stop.is_cancelled() && error == Error::Unavailable(Module::Mnemosyne) {
            return stopped();
        }
        error
    }
}

impl SessionSeat for Storage {
    fn withdraw_source<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<(), Unsure>> {
        self.seat.withdraw_source(id)
    }
}

impl RecordReader for Storage {
    fn fallen<'a>(
        &'a self,
        sources: &'a [SourceRef],
    ) -> BoxFuture<'a, Result<Vec<SourceRef>, Unsure>> {
        Box::pin(self.check(self.seat.fallen(sources)))
    }
    fn fallen_since<'a>(
        &'a self,
        after: u64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<(u64, SourceRef)>, Unsure>> {
        Box::pin(self.check(self.seat.fallen_since(after, limit)))
    }
    fn read<'a>(
        &'a self,
        engine: &'a str,
        owner: &'a Owner,
        after: u64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<Record>, Unsure>> {
        self.seat.read(engine, owner, after, limit)
    }
    fn done<'a>(
        &'a self,
        engine: &'a str,
        owner: &'a Owner,
        after: u64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<(u64, StepKey)>, Unsure>> {
        self.seat.done(engine, owner, after, limit)
    }
}

impl Commit for Storage {
    fn claim<'a>(
        &'a self,
        step: Step,
        now: At,
        hold_ms: u64,
        max_tries: u8,
    ) -> BoxFuture<'a, Result<Claimed, Unsure>> {
        self.seat.claim(step, now, hold_ms, max_tries)
    }
    fn release<'a>(&'a self, claim: Claim) -> BoxFuture<'a, Result<(), Unsure>> {
        self.seat.release(claim)
    }
    fn commit<'a>(
        &'a self,
        claim: Claim,
        proposals: Vec<Proposal>,
    ) -> BoxFuture<'a, Result<Committed, Unsure>> {
        self.seat.commit(claim, proposals)
    }
    fn stop<'a>(&'a self, engine: &'a str) -> BoxFuture<'a, Result<u64, Unsure>> {
        self.seat.stop(engine)
    }
    fn start<'a>(&'a self, engine: &'a str) -> BoxFuture<'a, Result<u64, Unsure>> {
        self.seat.start(engine)
    }
}
