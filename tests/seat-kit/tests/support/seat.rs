// SPDX-License-Identifier: MIT
use psyche_outlets::{At, BoxFuture, Owner, commit::*, outlets::SourceRef, seat_test::Bench};
use psyche_runtime::drive::seat::FileSeat;
use std::path::{Path, PathBuf};
use tokio::runtime::Builder;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Fault {
    Clean,
    Lost,
    Duplicate,
    Partial,
    Fence,
    Race,
    Withdrawal,
    Stale,
    Index,
}

pub struct Fixture {
    path: PathBuf,
    seat: FileSeat,
    fault: Fault,
}

impl Fixture {
    pub fn open(path: &Path, fault: Fault) -> Self {
        Self {
            path: path.to_owned(),
            seat: FileSeat::open(path).unwrap(),
            fault,
        }
    }
}

impl Bench for Fixture {
    fn seat(&self) -> &dyn Commit {
        self
    }

    fn reopen(&mut self) {
        self.seat = FileSeat::open(&self.path).unwrap();
    }

    fn put(&self, source: &SourceRef) {
        self.seat.put(source).unwrap();
    }

    fn withdraw(&self, id: &str) {
        if self.fault != Fault::Withdrawal {
            self.seat.withdraw(id).unwrap();
        }
    }

    // The file seat waits for its lock on a Tokio timer.
    fn block<T>(&self, future: BoxFuture<'_, T>) -> T {
        timed(future)
    }
}

fn timed<T>(future: impl Future<Output = T>) -> T {
    Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
        .block_on(future)
}

impl Commit for Fixture {
    fn claim<'a>(
        &'a self,
        step: Step,
        now: At,
        hold_ms: u64,
        max_tries: u8,
    ) -> BoxFuture<'a, Result<Claimed, Unsure>> {
        if self.fault != Fault::Race {
            return self.seat.claim(step, now, hold_ms, max_tries);
        }
        Box::pin(async move {
            let result = self
                .seat
                .claim(step.clone(), now, hold_ms, max_tries)
                .await?;
            Ok(match result {
                Claimed::Held(_) | Claimed::Already => Claimed::Yours(Claim::issue(step, 0, 0)),
                other => other,
            })
        })
    }

    fn release(&self, claim: Claim) -> BoxFuture<'_, Result<(), Unsure>> {
        self.seat.release(claim)
    }

    fn commit(
        &self,
        claim: Claim,
        mut proposals: Vec<Proposal>,
    ) -> BoxFuture<'_, Result<Committed, Unsure>> {
        Box::pin(async move {
            if self.fault == Fault::Lost {
                return Ok(Committed::Written(vec![1]));
            }
            if self.fault == Fault::Partial {
                proposals.truncate(1);
            }
            let result = self.seat.commit(claim, proposals).await?;
            Ok(match (self.fault, result) {
                (Fault::Fence, Committed::Refused(Refusal::NotHeld))
                | (Fault::Race, Committed::Refused(_) | Committed::Already(_)) => {
                    Committed::Written(vec![1])
                }
                (_, result) => result,
            })
        })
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
        Box::pin(async move {
            let mut keys = self.seat.done(engine, owner, after, limit).await?;
            if self.fault == Fault::Duplicate
                && let Some(key) = keys.first()
            {
                keys.push(key.clone());
            }
            Ok(keys)
        })
    }

    fn fallen<'a>(
        &'a self,
        sources: &'a [SourceRef],
    ) -> BoxFuture<'a, Result<Vec<SourceRef>, Unsure>> {
        if self.fault == Fault::Stale {
            return Box::pin(async { Ok(Vec::new()) });
        }
        self.seat.fallen(sources)
    }

    fn fallen_since(
        &self,
        after: u64,
        limit: usize,
    ) -> BoxFuture<'_, Result<Vec<(u64, SourceRef)>, Unsure>> {
        self.seat.fallen_since(after, limit)
    }

    fn stop<'a>(&'a self, engine: &'a str) -> BoxFuture<'a, Result<u64, Unsure>> {
        self.seat.stop(engine)
    }

    fn start<'a>(&'a self, engine: &'a str) -> BoxFuture<'a, Result<u64, Unsure>> {
        self.seat.start(engine)
    }
}
