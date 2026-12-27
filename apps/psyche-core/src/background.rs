// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Wake independent workers at startup, at planned times and after durable run ends.
use crate::live::Wall;
use psyche_model::Clock;
#[cfg(test)]
use psyche_outlets::commit::Commit;
use psyche_outlets::run::{Worker, WorkerError};
#[cfg(test)]
use psyche_runtime::drive::seat::FileSeat;
use psyche_runtime::{
    Live, Module,
    drive::{Driver, DriverSeat, Outcome, Runner},
    host::private::PrivateHost,
};
use psyche_types::{At, Cancel, Committed, Owner, Refusal};
use std::{sync::Arc, time::Duration};
use tokio::{
    runtime::Runtime,
    sync::{Notify, watch},
    task::JoinHandle,
    time::{Instant, sleep_until},
};

#[cfg(test)]
mod schedule;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod world;

// Independent of the seat's try limit: an unavailable model refunds its try.
const MAX_FAILURES: u32 = 3;

const MODEL_REFUSED: &str = "model refused the request";

async fn planned_wake(
    worker: &dyn Worker,
    owner: &Owner,
    scanned_at: At,
    clock: &dyn Clock,
    overdue_secs: &mut u64,
) -> Result<(), WorkerError> {
    // A deadline can pass during selection. Ask from the time next saw.
    let Some(at) = worker.wake_at(owner, scanned_at).await? else {
        return std::future::pending().await;
    };
    if at <= scanned_at {
        // A quiet worker can keep returning the same overdue time.
        tokio::time::sleep(Duration::from_secs(*overdue_secs)).await;
        *overdue_secs = (*overdue_secs * 2).min(60);
        return Ok(());
    }
    *overdue_secs = 1;
    // Limit the delay after suspend or a forward jump. A backwards jump
    // must not run the step early just because the timer expired.
    loop {
        let remaining = at.0.saturating_sub(clock.now().0);
        if remaining == 0 {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(remaining.min(60_000))).await;
    }
}

fn pending(worker: &str, reason: &str, attempts: u32) {
    eprintln!(
        "psyche: {worker} could not finish its step ({reason}, attempts: {attempts}). Leaving work pending."
    );
}

// The driver's cancellation flag alone cannot wake a sleeping job.
#[derive(Clone, Default)]
pub(crate) struct Stop {
    token: Cancel,
    signal: Arc<Notify>,
}

impl Stop {
    pub fn cancel(&self) {
        self.token.cancel();
        self.signal.notify_waiters();
    }

    async fn cancelled(&self) {
        let notified = self.signal.notified();
        if !self.token.is_cancelled() {
            notified.await;
        }
    }
}

pub(crate) struct Background {
    pub wake: watch::Sender<()>,
    pub cancel: Stop,
    pub wait: bool,
    pub live: Option<Live>,
    jobs: Vec<JoinHandle<()>>,
}

impl Background {
    pub fn new(wait: bool) -> Self {
        Self {
            wake: watch::channel(()).0,
            cancel: Stop::default(),
            wait,
            live: None,
            jobs: Vec::new(),
        }
    }

    pub fn start(
        &mut self,
        rt: &Runtime,
        host: Arc<PrivateHost>,
        seat: Arc<dyn DriverSeat>,
        owner: Owner,
        worker: impl Worker + 'static,
    ) {
        self.launch::<true>(rt.handle(), host, seat, owner, worker, Wall);
    }

    #[cfg(test)]
    fn start_with(
        &mut self,
        rt: &tokio::runtime::Handle,
        host: Arc<PrivateHost>,
        seat: Arc<dyn DriverSeat>,
        owner: Owner,
        worker: impl Worker + 'static,
        clock: impl Clock + 'static,
    ) {
        self.launch::<false>(rt, host, seat, owner, worker, clock);
    }

    fn launch<const PROCESS_START: bool>(
        &mut self,
        rt: &tokio::runtime::Handle,
        host: Arc<PrivateHost>,
        seat: Arc<dyn DriverSeat>,
        owner: Owner,
        worker: impl Worker + 'static,
        clock: impl Clock + 'static,
    ) {
        let mut wakes = self.wake.subscribe();
        let cancel = self.cancel.clone();
        let report_wait = self.wait;
        let live = self.live.clone();
        self.jobs.push(rt.spawn(async move {
            let module = match worker.name() {
                "moirai" => Module::Moirai,
                "world" => Module::Cradle,
                _ => Module::Icarus,
            };
            let stop = |cause| {
                if let Some(live) = &live {
                    live.health().stop(cause);
                }
                cancel.cancel();
            };
            if seat.start(worker.name()).await.is_err() {
                stop(Module::Mnemosyne);
                return;
            }
            if PROCESS_START {
                let name = worker.name();
                match seat.halted(name, &owner).await {
                    Ok(Some(_)) => {
                        if seat.resume(name, &owner).await.is_err() {
                            return stop(Module::Mnemosyne);
                        }
                    }
                    Ok(None) => {}
                    Err(_) => return stop(Module::Mnemosyne),
                }
            }
            let driver = Driver {
                seat,
                host: Runner::Private(&host),
                owner: &owner,
                hold_ms: 30_000,
                max_tries: 3,
            };
            let mut held: Option<(At, Instant)> = None;
            let mut refused_until = None;
            let mut overdue_secs = 1;
            let mut failures = 0_u32;
            let mut first = true;
            'wake: loop {
                while !cancel.token.is_cancelled() {
                    let started = Instant::now();
                    let mut now = clock.now();
                    // A backwards wall jump cannot renew the same lease.
                    if let Some((until, deadline)) = held
                        && started >= deadline
                    {
                        now = now.max(until);
                    }
                    let result = driver.work(&worker, now, &cancel.token).await;
                    if result.lost_receipts != 0 {
                        eprintln!(
                            "psyche: missing {} usage receipts for {}",
                            result.lost_receipts,
                            worker.name()
                        );
                    }
                    let previous = held.take();
                    let prior_refusal = refused_until.take();
                    let cause = match result.outcome {
                        Outcome::ModelFailed(_) => Module::Gateway,
                        Outcome::Unsure(_) => Module::Mnemosyne,
                        _ => module,
                    };
                    let (reason, stop_on_close) = match result.outcome {
                        Outcome::Committed(Committed::Written(_) | Committed::Already(_))
                        | Outcome::Already => {
                            if (first || failures > 0) && let Some(live) = &live
                                && live.worker_progress(module, true).await.is_err() {
                                return stop(Module::Mnemosyne);
                            }
                            first = false;
                            failures = 0;
                            overdue_secs = 1;
                            tokio::task::yield_now().await;
                            continue;
                        }
                        Outcome::Quiet => {
                            // A wake or shutdown also interrupts the schedule lookup.
                            tokio::select! {
                                biased;
                                _ = cancel.cancelled() => return,
                                wake = wakes.changed() => match wake {
                                    Ok(()) => {
                                        overdue_secs = 1;
                                        continue 'wake;
                                    }
                                    Err(_) => return,
                                },
                                result = planned_wake(&worker, &owner, now, &clock, &mut overdue_secs) => match result {
                                    Ok(()) => continue 'wake,
                                    Err(_) => ("worker could not schedule work", false),
                                },
                            }
                        }
                        Outcome::Yielded => break,
                        Outcome::Held(until) => {
                            // Another holder can take over during retry backoff.
                            refused_until = prior_refusal.filter(|&expiry| expiry == until);
                            let mut deadline = started + Duration::from_millis(until.0 - now.0);
                            if let Some((prior, end)) = previous
                                && prior == until
                            {
                                deadline = deadline.min(end);
                            } else if report_wait {
                                eprintln!(
                                    "psyche: waiting for {} until {} (Unix milliseconds)",
                                    worker.name(),
                                    until.0
                                );
                            }
                            held = Some((until, deadline));
                            // Drain ordinary leases even after the sender closes.
                            // A refused request stays pending instead.
                            tokio::select! {
                                _ = cancel.cancelled() => return,
                                wake = async {
                                    let wake = wakes.changed().await;
                                    if wake.is_err() && refused_until.is_none() {
                                        std::future::pending().await
                                    } else {
                                        wake
                                    }
                                } => if wake.is_err() {
                                    pending(worker.name(), MODEL_REFUSED, failures);
                                    return;
                                } else {
                                    overdue_secs = 1;
                                },
                                _ = sleep_until(deadline) => {},
                            }
                            continue;
                        }
                        Outcome::TimedOut => {
                            eprintln!(
                                "psyche: {} ran out of time before a model call",
                                worker.name()
                            );
                            // Reclaim if expired, otherwise Held supplies the deadline.
                            tokio::task::yield_now().await;
                            continue;
                        }
                        Outcome::Cancelled => return,
                        Outcome::Halted(_) => {
                            eprintln!(
                                "psyche: {} stopped after three consecutive give-ups. Open psyche again to retry with new work.",
                                worker.name()
                            );
                            return stop(module);
                        }
                        // The seat counts unreadable answers through to give-up.
                        Outcome::Unreadable => ("unreadable answer", false),
                        // Leave a refused request pending rather than holding up exit.
                        Outcome::ModelRefused(_, until) => {
                            refused_until = Some(until);
                            (MODEL_REFUSED, true)
                        }
                        Outcome::ModelFailed(_) => ("model unavailable", false),
                        Outcome::Worker(_) => ("worker could not select work", false),
                        Outcome::Unsure(_) => ("engine storage could not confirm the step", false),
                        // Ask for fresh work, never replay a rejected or uncertain write.
                        Outcome::Refused(reason)
                        | Outcome::Committed(Committed::Refused(reason)) => match reason {
                            Refusal::Stopped => return stop(module),
                            Refusal::Changed
                            | Refusal::NotHeld
                            | Refusal::Withdrawn
                            | Refusal::NotAllowed
                            | Refusal::Invalid => ("step refused", false),
                        },
                    };
                    // Unreadable and refused answers retain a counted seat claim.
                    // Connection and selection failures have no such receipt.
                    // A withdrawn or superseded proposal also needs a fresh
                    // selection. It says nothing about engine availability.
                    if !matches!(result.outcome, Outcome::Unreadable | Outcome::ModelRefused(..)
                        | Outcome::Refused(Refusal::Changed | Refusal::NotHeld | Refusal::Withdrawn)
                        | Outcome::Committed(Committed::Refused(Refusal::Changed | Refusal::NotHeld | Refusal::Withdrawn))) {
                        let attempts = if let Some(live) = &live {
                            match live.worker_progress(module, false).await {
                                Ok(attempts) => attempts,
                                Err(_) => return stop(Module::Mnemosyne),
                            }
                        } else {
                            failures.saturating_add(1)
                        };
                        if attempts >= MAX_FAILURES {
                            return stop(cause);
                        }
                        failures = attempts - 1;
                    }
                    if failures == 0 {
                        eprintln!(
                            "psyche: {} could not finish its step ({reason}). Will ask again.",
                            worker.name()
                        );
                    }
                    let delay = Duration::from_secs((1 << failures.min(6)).min(60));
                    failures = failures.saturating_add(1);
                    // Wakes coalesce during backoff. Only shutdown may cut it short.
                    tokio::select! {
                        _ = cancel.cancelled() => return,
                        _ = async { while wakes.changed().await.is_ok() { overdue_secs = 1; } },
                            if report_wait && stop_on_close => {
                            pending(worker.name(), reason, failures);
                            return;
                        }
                        _ = sleep_until(Instant::now() + delay) => {}
                    }
                }
                // A wake during a step is retained, even if the sender has
                // since closed. Several new runs need only one fresh scan.
                tokio::select! {
                    _ = cancel.cancelled() => return,
                    wake = wakes.changed() => if wake.is_err() { return },
                }
                overdue_secs = 1;
            }
        }));
    }

    pub async fn finish(self, interrupted: bool) {
        if !self.wait || interrupted {
            self.cancel.cancel();
        }
        drop(self.wake);
        for job in self.jobs {
            if job.await.is_err() {
                eprintln!("psyche: background worker stopped unexpectedly");
            }
        }
    }
}
