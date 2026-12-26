// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Wake independent workers at startup and after each durable run end.
use crate::live::Wall;
use psyche_model::Clock;
use psyche_outlets::{commit::Commit, run::Worker};
use psyche_runtime::{
    drive::{Driver, Outcome, Runner, seat::FileSeat},
    host::private::PrivateHost,
};
use psyche_types::{Cancel, Committed, Owner};
use std::sync::Arc;
use tokio::{runtime::Runtime, sync::watch, task::JoinHandle};

pub(crate) struct Background {
    pub wake: watch::Sender<()>,
    pub cancel: Cancel,
    pub wait: bool,
    jobs: Vec<JoinHandle<()>>,
}

impl Background {
    pub fn new(wait: bool) -> Self {
        Self {
            wake: watch::channel(()).0,
            cancel: Cancel::default(),
            wait,
            jobs: Vec::new(),
        }
    }

    pub fn start(
        &mut self,
        rt: &Runtime,
        host: Arc<PrivateHost>,
        seat: Arc<FileSeat>,
        owner: Owner,
        worker: impl Worker + 'static,
    ) {
        let mut wakes = self.wake.subscribe();
        let cancel = self.cancel.clone();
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
            loop {
                while !cancel.is_cancelled() {
                    let result = driver.work(&worker, Wall.now(), &cancel).await;
                    if result.lost_receipts != 0 {
                        eprintln!(
                            "psyche: missing {} usage receipts for {}",
                            result.lost_receipts,
                            worker.name()
                        );
                    }
                    match result.outcome {
                        Outcome::Committed(Committed::Written(_) | Committed::Already(_))
                        | Outcome::Already => tokio::task::yield_now().await,
                        Outcome::Quiet | Outcome::Yielded | Outcome::Held(_) => break,
                        Outcome::TimedOut => {
                            eprintln!(
                                "psyche: {} ran out of time before a model call",
                                worker.name()
                            );
                            // Recheck the lease. If still held, wait for the next wake.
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
                if cancel.is_cancelled() || wakes.changed().await.is_err() {
                    return;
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
