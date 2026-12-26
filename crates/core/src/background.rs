// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Wake independent workers at startup and after each durable run end.
use crate::live::Wall;
use psyche_model::Clock;
#[cfg(test)]
use psyche_outlets::commit::Commit;
use psyche_outlets::run::Worker;
#[cfg(test)]
use psyche_runtime::drive::seat::FileSeat;
use psyche_runtime::{
    drive::{Driver, DriverSeat, Outcome, Runner},
    host::private::PrivateHost,
};
use psyche_types::{At, Cancel, Committed, Owner};
use std::{sync::Arc, time::Duration};
use tokio::{
    runtime::Runtime,
    sync::{Notify, watch},
    task::JoinHandle,
    time::{Instant, sleep_until},
};

#[cfg(test)]
mod tests;
#[cfg(test)]
mod world;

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
    jobs: Vec<JoinHandle<()>>,
}

impl Background {
    pub fn new(wait: bool) -> Self {
        Self {
            wake: watch::channel(()).0,
            cancel: Stop::default(),
            wait,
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
        self.start_with(rt.handle(), host, seat, owner, worker, Wall);
    }

    fn start_with(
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
        self.jobs.push(rt.spawn(async move {
            if seat.start(worker.name()).await.is_err() {
                eprintln!("psyche: cannot start {}", worker.name());
                return;
            }
            let driver = Driver {
                seat,
                host: Runner::Private(&host),
                owner: &owner,
                hold_ms: 30_000,
                max_tries: 3,
            };
            let mut held: Option<(At, Instant)> = None;
            loop {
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
                    match result.outcome {
                        Outcome::Committed(Committed::Written(_) | Committed::Already(_))
                        | Outcome::Already => tokio::task::yield_now().await,
                        Outcome::Quiet | Outcome::Yielded => break,
                        Outcome::Held(until) => {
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
                            // Closing the sender drains work under --wait-engines.
                            // Only an actual new wake interrupts the timer.
                            tokio::select! {
                                _ = cancel.cancelled() => return,
                                Ok(()) = wakes.changed() => {},
                                _ = sleep_until(deadline) => {},
                            }
                        }
                        Outcome::TimedOut => {
                            eprintln!(
                                "psyche: {} ran out of time before a model call",
                                worker.name()
                            );
                            // Reclaim if expired, otherwise Held supplies the deadline.
                            tokio::task::yield_now().await;
                        }
                        Outcome::Cancelled => return,
                        _ => {
                            eprintln!("psyche: {} could not finish its step", worker.name());
                            return;
                        }
                    }
                }
                // A wake during a step is retained, even if the sender has
                // since closed. Several new runs need only one fresh scan.
                tokio::select! {
                    _ = cancel.cancelled() => return,
                    wake = wakes.changed() => if wake.is_err() { return },
                }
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
