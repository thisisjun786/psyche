// SPDX-License-Identifier: MIT
//! Run at most one proposed step per wake.
pub mod receipts;
pub mod seat;
pub mod seat_test;
pub mod worker_test;
use crate::host::private::PrivateHost;
use psyche_outlets::{
    At, BoxFuture, Cancel, Owner,
    commit::{Claim, Claimed, Commit, Committed, Proposal, Refusal, StepKey, Unsure},
    model::Usage,
    run::{Asked, Host, PrivateEnd, Runs, Todo, Worker, WorkerError},
};
use std::{sync::Arc, time::Duration};
use tokio::time::Instant;

/// A caller chooses when to wake again. No work is queued here.
pub struct Driver<'a> {
    pub seat: Arc<dyn DriverSeat>,
    pub host: Runner<'a>,
    pub owner: &'a Owner,
    pub hold_ms: u64,
    pub max_tries: u8,
}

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

// Twelve halvings fit a 4096-line batch down to one line. Share this
// budget across the claim so a worker trimming one byte cannot monopolize it.
const MAX_SHORTENINGS: u64 = 12;

fn lease(todo: &Todo, minimum: u64) -> u64 {
    let Todo::Ask(_, runs) = todo else {
        return minimum.max(1);
    };
    // A run's wall limit includes its transport retries, waits and shape repairs.
    // All reductions share one extra run, even if several runs need them.
    let mut total = 0u64;
    let mut longest = 0u64;
    for run in runs.iter() {
        longest = longest.max(run.limits.ms);
        total = total.saturating_add(run.limits.ms);
    }
    minimum.max(total.saturating_add(longest)).max(1)
}

struct Budget {
    started: Instant,
    hold: Duration,
    until: At,
}

impl Budget {
    fn left(&self, at: Instant, reserved_ms: u128) -> u64 {
        let left = self.hold.saturating_sub(at.duration_since(self.started));
        // Round down. A fraction of a millisecond cannot fund a call.
        left.as_millis().saturating_sub(reserved_ms) as u64
    }
}

pub enum Runner<'a> {
    Private(&'a PrivateHost),
    /// Alternative hosts must honor limits.ms and check sources on internal retries.
    Other(&'a dyn Host),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    BudgetDeferred(psyche_types::BudgetStop),
    Quiet,
    Already,
    Held(At),
    Refused(Refusal),
    Committed(Committed),
    /// No time left to start a call. The attempt counts until the next claim.
    TimedOut,
    Unreadable,
    /// The counted claim stays held until this wall time.
    ModelRefused(String, At),
    Halted([StepKey; 3]),
    Cancelled,
    Yielded,
    LocalPolicyBlock,
    ModelFailed(String),
    Worker(WorkerError),
    Unsure(Unsure),
}

/// A receipt survives even if the seat failed after the model answered.
#[derive(Debug)]
pub struct Work {
    pub outcome: Outcome,
    pub usage: Vec<Usage>,
    /// Unwritten receipts or unexpected measurements during this wake.
    pub lost_receipts: usize,
}

#[derive(Default)]
struct Tally {
    usage: Vec<Usage>,
    log: Option<receipts::ClaimLog>,
}

impl Driver<'_> {
    pub async fn work(&self, worker: &dyn Worker, now: At, cancel: &Cancel) -> Work {
        let mut tally = Tally::default();
        let outcome = self
            .step(worker, now, cancel, &mut tally)
            .await
            .unwrap_or_else(Outcome::Unsure);
        Work {
            outcome,
            usage: tally.usage,
            lost_receipts: tally.log.map_or(0, |log| log.lost()),
        }
    }

    async fn step(
        &self,
        worker: &dyn Worker,
        now: At,
        cancel: &Cancel,
        tally: &mut Tally,
    ) -> Result<Outcome, Unsure> {
        // The seat's expiry is relative to the caller's wake time, even if
        // selecting work or persisting the claim takes time.
        let started = Instant::now();
        if cancel.is_cancelled() {
            return Ok(Outcome::Cancelled);
        }
        if let Some(keys) = self.seat.halted(worker.name(), self.owner).await? {
            return Ok(Outcome::Halted(keys));
        }
        let todo = match worker.next(self.owner, now).await {
            Ok(Some(todo)) => todo,
            Ok(None) => return Ok(Outcome::Quiet),
            Err(e) => return Ok(Outcome::Worker(e)),
        };
        let step = match &todo {
            Todo::Ask(step, _) | Todo::Ready(step, _) => step,
        };
        if step.owner != *self.owner
            || step.engine != worker.name()
            || matches!(&todo, Todo::Ask(_, runs) if runs.iter().any(|run| run.owner != *self.owner))
        {
            return Ok(Outcome::Refused(Refusal::NotAllowed));
        }
        if cancel.is_cancelled() {
            return Ok(Outcome::Cancelled);
        }
        let hold = lease(&todo, self.hold_ms);
        let until = At(now.0.saturating_add(hold));
        let budget = Budget {
            started,
            hold: Duration::from_millis(until.0 - now.0),
            until,
        };
        let claim = match self
            .seat
            .claim(step.clone(), now, hold, self.max_tries)
            .await?
        {
            Claimed::Already => return Ok(Outcome::Already),
            Claimed::Held(until) => return Ok(Outcome::Held(until)),
            Claimed::No(reason) => return Ok(Outcome::Refused(reason)),
            Claimed::GiveUp(c) => {
                return self
                    .finish(c, (worker.give_up(step), Disposition::GiveUp), cancel)
                    .await;
            }
            Claimed::Yours(c) => c,
        };
        let batch = match todo {
            Todo::Ready(_, proposals) => (proposals, Disposition::Ready),
            Todo::Ask(_, run) => {
                match self.draw(worker, &claim, run, cancel, tally, budget).await {
                    Ok(batch) => batch,
                    // Leave the counted attempt in place until the lease expires.
                    Err(
                        reason @ (Outcome::TimedOut
                        | Outcome::Unreadable
                        | Outcome::ModelRefused(..)),
                    ) if !cancel.is_cancelled() => {
                        return Ok(reason);
                    }
                    Err(reason) => {
                        self.seat.release(claim).await?;
                        return Ok(if cancel.is_cancelled() {
                            Outcome::Cancelled
                        } else {
                            reason
                        });
                    }
                }
            }
        };
        self.finish(claim, batch, cancel).await
    }

    async fn finish(
        &self,
        claim: Claim,
        (proposals, disposition): (Vec<Proposal>, Disposition),
        cancel: &Cancel,
    ) -> Result<Outcome, Unsure> {
        if cancel.is_cancelled() {
            self.seat.release(claim).await?;
            return Ok(Outcome::Cancelled);
        }
        claim
            .commit_with(self.seat.as_ref(), |seat, claim| {
                seat.finish_step(claim, proposals, disposition)
            })
            .await
            .map(Outcome::Committed)
    }

    async fn draw(
        &self,
        worker: &dyn Worker,
        claim: &Claim,
        runs: Runs,
        cancel: &Cancel,
        tally: &mut Tally,
        budget: Budget,
    ) -> Result<(Vec<Proposal>, Disposition), Outcome> {
        let step = claim.step();
        let mut remaining = MAX_SHORTENINGS;
        let mut answers = Vec::new();
        let mut guarded;
        let host = match self.host {
            Runner::Private(host) => {
                guarded = host.guarded(self.seat.clone(), step.basis.clone());
                tally.log = guarded.bind_receipts(claim);
                Runner::Private(&guarded)
            }
            Runner::Other(host) => Runner::Other(host),
        };
        let mut reserved: u128 = runs.iter().map(|run| u128::from(run.limits.ms)).sum();
        for mut asked in std::iter::once(*runs.first).chain(runs.others) {
            reserved -= u128::from(asked.limits.ms);
            loop {
                if asked.owner != *self.owner {
                    return Err(Outcome::Refused(Refusal::NotAllowed));
                }
                if cancel.is_cancelled() {
                    return Err(Outcome::Cancelled);
                }
                if matches!(self.host, Runner::Other(_))
                    && !crate::host::fallen(self.seat.as_ref(), &step.basis)
                        .await
                        .map_err(Outcome::Unsure)?
                        .is_empty()
                {
                    return Err(Outcome::Refused(Refusal::Withdrawn));
                }
                if cancel.is_cancelled() {
                    return Err(Outcome::Cancelled);
                }
                let looks = worker.looks().map(|reader| (step, reader));
                if !asked.looks.is_empty() && looks.is_none() {
                    return Err(Outcome::ModelRefused(
                        "missing look handler".into(),
                        budget.until,
                    ));
                }
                let mut request = asked.clone();
                let at = Instant::now();
                asked.limits.ms = asked.limits.ms.min(budget.left(at, reserved));
                if asked.limits.ms == 0 {
                    return Err(Outcome::TimedOut);
                }
                request.limits.ms = asked.limits.ms;
                let result = match host {
                    Runner::Private(host) => {
                        host.private_at(request, looks, cancel, Some(at)).await
                    }
                    Runner::Other(host) => host.private(request, looks, cancel).await,
                };
                tally.usage.extend(result.usage);
                if cancel.is_cancelled() {
                    return Err(Outcome::Cancelled);
                }
                match result.end {
                    PrivateEnd::Answer(json) => {
                        answers.push((asked, json));
                        break;
                    }
                    PrivateEnd::BudgetDeferred(reason) => {
                        return Err(Outcome::BudgetDeferred(reason));
                    }
                    PrivateEnd::Unreadable => return Err(Outcome::Unreadable),
                    PrivateEnd::Refused(reason) => {
                        return Err(Outcome::ModelRefused(reason, budget.until));
                    }
                    PrivateEnd::Cancelled => return Err(Outcome::Cancelled),
                    PrivateEnd::Yielded => return Err(Outcome::Yielded),
                    PrivateEnd::LocalPolicyBlock => return Err(Outcome::LocalPolicyBlock),
                    PrivateEnd::ModelFailed(reason) => return Err(Outcome::ModelFailed(reason)),
                    PrivateEnd::TooLong => {
                        if remaining == 0 {
                            return Ok((worker.give_up(step), Disposition::GiveUp));
                        }
                        let Some(mut smaller) = worker.shorter(step, &asked) else {
                            return Ok((worker.give_up(step), Disposition::GiveUp));
                        };
                        if cancel.is_cancelled() {
                            return Err(Outcome::Cancelled);
                        }
                        if smaller.input.len() >= asked.input.len() {
                            return Ok((worker.give_up(step), Disposition::GiveUp));
                        }
                        if !self
                            .seat
                            .retry_allowed(claim)
                            .await
                            .map_err(Outcome::Unsure)?
                        {
                            return Err(Outcome::Refused(Refusal::Stopped));
                        }
                        smaller.limits.ms = smaller.limits.ms.min(asked.limits.ms);
                        if let Some(log) = &tally.log {
                            log.shortened();
                        }
                        remaining -= 1;
                        asked = smaller;
                    }
                }
            }
        }
        let asked: Vec<_> = answers
            .iter()
            .map(|(run, answer)| Asked { run, answer })
            .collect();
        worker
            .read(step, &asked)
            .map(|proposals| (proposals, Disposition::Answer))
            .map_err(|_| Outcome::Unreadable)
    }
}
