// SPDX-License-Identifier: AGPL-3.0-only
//! Wake independent workers at startup, at planned times and after durable run ends.
use crate::{Report, engines::Engines};
#[cfg(test)]
use psys_outlets::commit::Commit;
use psys_outlets::run::Worker;
#[cfg(test)]
use psys_runtime::drive::seat::FileSeat;
use psys_runtime::{
    Live, Module,
    drive::{Driver, DriverSeat, Outcome, Runner},
    host::private::PrivateHost,
};
use psys_types::{At, Cancel, Committed, Owner, Refusal};
use std::{
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};
use tokio::{
    runtime::Runtime,
    sync::watch,
    task::JoinHandle,
    time::{Instant, sleep_until},
};

mod activity;
#[cfg(test)]
mod schedule;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod world;

pub use activity::{Activities, Activity, Doing};

/// The host's wall clock. A test can hold or move it.
pub type Clock = dyn Fn() -> At + Send + Sync;

pub(crate) fn wall() -> At {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    At(since.unwrap_or_default().as_millis() as u64)
}

// Independent of the seat's try limit: an unavailable model refunds its try.
const MAX_FAILURES: u32 = Live::WORKER_FAILURE_LIMIT;

const MODEL_REFUSED: &str = "model refused the request";
const MODEL_UNAVAILABLE: &str = "model unavailable";

async fn planned_wake(at: At, scanned_at: At, clock: &Clock, overdue_secs: &mut u64) {
    if at <= scanned_at {
        // A quiet worker can keep returning the same overdue time.
        tokio::time::sleep(Duration::from_secs(*overdue_secs)).await;
        *overdue_secs = (*overdue_secs * 2).min(60);
        return;
    }
    *overdue_secs = 1;
    // Limit the delay after suspend or a forward jump. A backwards jump
    // must not run the step early just because the timer expired.
    loop {
        let remaining = at.0.saturating_sub(clock().0);
        if remaining == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(remaining.min(60_000))).await;
    }
}

fn pending(report: &Report, worker: &str, reason: &str, attempts: u32, advice: &str) {
    let advice = about_model(reason, advice);
    report(&format!(
        "{worker} could not finish its step ({reason}, attempts: {attempts}). Leaving work pending.{advice}"
    ));
}

/// The product's advice, if the model is the reason.
fn about_model(reason: &str, advice: &str) -> String {
    if advice.is_empty() || ![MODEL_REFUSED, MODEL_UNAVAILABLE].contains(&reason) {
        return String::new();
    }
    format!(" {advice}")
}

/// The workers that still run, by the part each stands for. One part can have several: every
/// space of a world has its own worker.
#[derive(Clone, Default)]
struct Running(Arc<Mutex<Vec<Module>>>);

impl Running {
    fn with<T>(&self, of: impl FnOnce(&mut Vec<Module>) -> T) -> T {
        of(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn join(&self, module: &Module) {
        self.with(|all| all.push(module.clone()));
    }

    /// Whether the part has no other worker.
    fn alone(&self, module: &Module) -> bool {
        self.with(|all| all.iter().filter(|one| *one == module).count() <= 1)
    }
}

struct WorkerRun {
    live: Option<Live>,
    /// Stops this worker and no other.
    cancel: Cancel,
    /// Stops every worker.
    all: Cancel,
    running: Running,
    /// Still counted among the running ones.
    counted: bool,
    module: Module,
    name: String,
    activities: Activities,
}

impl WorkerRun {
    fn doing(&self, doing: Doing) {
        self.activities.update(&self.name, |now| now.doing = doing);
    }

    /// This worker cannot go on. The run ends with it only if its part has no other worker left
    /// or the records themselves are out of reach.
    fn stop(&mut self, cause: Module) {
        self.cancel.cancel();
        let alone = self.leave();
        if alone || cause == Module::Mnemosyne {
            if let Some(live) = &self.live {
                live.health().stop(cause);
            }
            self.all.cancel();
        }
    }

    /// Two that fail at once leave one after the other, so the later one is alone.
    fn leave(&mut self) -> bool {
        if !std::mem::take(&mut self.counted) {
            return false;
        }
        self.running.with(|all| {
            if let Some(at) = all.iter().position(|one| *one == self.module) {
                all.swap_remove(at);
            }
            !all.contains(&self.module)
        })
    }
}

impl Drop for WorkerRun {
    fn drop(&mut self) {
        // Tokio catches a panic long before the host joins the job at shutdown.
        if std::thread::panicking() {
            self.stop(self.module.clone());
        }
        self.leave();
        self.doing(Doing::Stopped);
    }
}

/// Runs each engine's worker beside the conversation, retries it with growing
/// delays and stops the run when a required engine cannot go on. A worker that fails or is
/// stopped leaves the others alone, also those of the same engine.
pub struct Background {
    /// Shared, so that what only rings it can hold it weakly and never keeps the run open.
    pub wake: Arc<watch::Sender<()>>,
    pub cancel: Cancel,
    pub wait: bool,
    /// A model that cannot answer never stops the conversation. The worker
    /// leaves its work pending and asks again later.
    pub outlive_outage: bool,
    /// Follows a report that the model refused or did not answer, like which
    /// setting names it. Empty adds nothing.
    pub model_advice: String,
    pub live: Option<Live>,
    engines: Engines,
    report: Report,
    jobs: Vec<JoinHandle<()>>,
    stops: Vec<(String, Cancel)>,
    running: Running,
    activities: Activities,
}

/// How another background beside this one opens. See [`Background::apart`].
#[derive(Clone)]
pub struct Apart {
    wait: bool,
    outlive_outage: bool,
    model_advice: String,
    engines: Engines,
    report: Report,
    activities: Activities,
}

impl Apart {
    /// Its workers show among the activities of the first one.
    #[must_use]
    pub fn open(&self) -> Background {
        let engines = self.engines.clone();
        let mut background = Background::new(self.wait, engines, self.report.clone());
        background.outlive_outage = self.outlive_outage;
        background.model_advice.clone_from(&self.model_advice);
        background.activities = self.activities.clone();
        background
    }
}

impl Background {
    pub fn new(wait: bool, engines: Engines, report: Report) -> Self {
        Self {
            wake: Arc::new(watch::channel(()).0),
            cancel: Cancel::default(),
            wait,
            outlive_outage: false,
            model_advice: String::new(),
            live: None,
            engines,
            report,
            jobs: Vec::new(),
            stops: Vec::new(),
            running: Running::default(),
            activities: Activities::default(),
        }
    }

    /// What the workers are doing, for a status view.
    pub fn activities(&self) -> Activities {
        self.activities.clone()
    }

    /// Stops the worker of this name alone, like one space whose owner closed it. It finishes
    /// letting go of its step. Nothing happens without such a worker.
    pub fn stop(&self, name: &str) {
        for (_, cancel) in self.stops.iter().filter(|(one, _)| one == name) {
            cancel.cancel();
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
        self.start_on(rt.handle(), host, seat, owner, worker);
    }

    /// The same from a task, which knows only the handle of its runtime.
    pub fn start_on(
        &mut self,
        rt: &tokio::runtime::Handle,
        host: Arc<PrivateHost>,
        seat: Arc<dyn DriverSeat>,
        owner: Owner,
        worker: impl Worker + 'static,
    ) {
        self.launch::<true>(rt, host, seat, owner, worker, Arc::new(wall));
    }

    /// Opens further backgrounds whose workers come and go while this one runs. One that cannot
    /// go on ends neither these workers nor the conversation.
    pub fn apart(&self) -> Apart {
        Apart {
            wait: self.wait,
            outlive_outage: self.outlive_outage,
            model_advice: self.model_advice.clone(),
            engines: self.engines.clone(),
            report: self.report.clone(),
            activities: self.activities.clone(),
        }
    }

    #[cfg(test)]
    fn start_with(
        &mut self,
        rt: &tokio::runtime::Handle,
        host: Arc<PrivateHost>,
        seat: Arc<dyn DriverSeat>,
        owner: Owner,
        worker: impl Worker + 'static,
        clock: Arc<Clock>,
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
        clock: Arc<Clock>,
    ) {
        let mut wakes = self.wake.subscribe();
        let report_wait = self.wait;
        let advice = self.model_advice.clone();
        let outlive_outage = self.outlive_outage;
        let (engines, report) = (self.engines.clone(), self.report.clone());
        let (cancel, all) = (Cancel::default(), self.cancel.clone());
        self.stops.push((worker.name().into(), cancel.clone()));
        let module = engines.module(worker.name());
        self.running.join(&module);
        let mut run = WorkerRun {
            live: self.live.clone(),
            cancel: cancel.clone(),
            all: all.clone(),
            running: self.running.clone(),
            counted: true,
            module: module.clone(),
            name: worker.name().into(),
            activities: self.activities.clone(),
        };
        // Known from here on, even before the runtime first polls the job.
        run.doing(Doing::Idle);
        let job = async move {
            let cancel = &run.cancel.clone();
            let live = &run.live.clone();
            let live = live.as_ref();
            let mut repair = live.is_some_and(|live| live.pending_repair(module.clone()));
            if cancel.is_cancelled() {
                return;
            }
            if seat.start(worker.name()).await.is_err() {
                return run.stop(Module::Mnemosyne);
            }
            if PROCESS_START {
                let name = worker.name();
                match seat.halted(name, &owner).await {
                    Ok(Some(_)) => {
                        if seat.resume(name, &owner).await.is_err() {
                            return run.stop(Module::Mnemosyne);
                        }
                    }
                    Ok(None) => {}
                    Err(_) => return run.stop(Module::Mnemosyne),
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
                while !cancel.is_cancelled() {
                    let started = Instant::now();
                    let mut now = clock();
                    // A backwards wall jump cannot renew the same lease.
                    if let Some((until, deadline)) = held
                        && started >= deadline
                    {
                        now = now.max(until);
                    }
                    run.doing(Doing::Working);
                    let result = driver.work(&worker, now, cancel).await;
                    host.let_go();
                    if result.lost_receipts != 0 {
                        report(&format!(
                            "missing {} usage receipts for {}",
                            result.lost_receipts,
                            worker.name()
                        ));
                    }
                    let previous = held.take();
                    let prior_refusal = refused_until.take();
                    let cause = match result.outcome {
                        Outcome::ModelFailed(_) | Outcome::ModelLater { .. } => Module::Gateway,
                        Outcome::Unsure(_) => Module::Mnemosyne,
                        _ => module.clone(),
                    };
                    let mut asked = Duration::ZERO;
                    let (reason, stop_on_close) = match result.outcome {
                        Outcome::Committed(Committed::Written(_) | Committed::Already(_))
                        | Outcome::Already => {
                            run.activities.update(&run.name, |a| {
                                a.steps += 1;
                                a.failures = 0;
                            });
                            if (first || failures > 0)
                                && let Some(live) = live
                                && live.worker_progress(module.clone(), Ok(())).await.is_err()
                            {
                                return run.stop(Module::Mnemosyne);
                            }
                            repair = false;
                            first = false;
                            failures = 0;
                            overdue_secs = 1;
                            tokio::task::yield_now().await;
                            continue;
                        }
                        Outcome::Quiet => {
                            // A deadline can pass during selection. Ask from the time next saw.
                            let schedule = tokio::select! {
                                biased;
                                _ = cancel.cancelled() => return,
                                wake = wakes.changed() => match wake {
                                    Ok(()) => {
                                        overdue_secs = 1;
                                        continue 'wake;
                                    }
                                    Err(_) => return,
                                },
                                result = worker.wake_at(&owner, now) => result,
                            };
                            if let Ok(at) = schedule {
                                run.activities.update(&run.name, |a| {
                                    a.doing = Doing::Idle;
                                    a.failures = 0;
                                    a.caught_up = Some(now);
                                });
                                // An idle scan confirms progress only after the schedule
                                // lookup succeeds. A wake by itself leaves the streak intact.
                                if (first || failures > 0)
                                    && let Some(live) = live
                                    && live.worker_progress(module.clone(), Ok(())).await.is_err()
                                {
                                    return run.stop(Module::Mnemosyne);
                                }
                                repair = false;
                                first = false;
                                failures = 0;
                                let Some(at) = at else { break };
                                tokio::select! {
                                    _ = cancel.cancelled() => return,
                                    wake = wakes.changed() => {
                                        if wake.is_err() { return; }
                                        overdue_secs = 1;
                                    }
                                    _ = planned_wake(at, now, &*clock, &mut overdue_secs) => {}
                                }
                                continue 'wake;
                            }
                            ("worker could not schedule work", false)
                        }
                        // Nothing was tried. Look again once it is this worker's turn, so that
                        // whatever came due meanwhile is one fresh scan.
                        Outcome::InLine(ref model) => {
                            run.doing(Doing::Waiting("other work goes first"));
                            tokio::select! {
                                _ = cancel.cancelled() => return,
                                () = host.turn(model) => {}
                                // Waiting for a limit to pass must not hold up exit.
                                () = async {
                                    while wakes.changed().await.is_ok() {}
                                    while !host.resting(model) {
                                        tokio::time::sleep(Duration::from_secs(1)).await;
                                    }
                                }, if report_wait => {
                                    pending(&report, worker.name(), "model busy", failures, &advice);
                                    return;
                                }
                            }
                            continue;
                        }
                        // The person needed the place. The step begins again in its turn.
                        Outcome::Yielded if host.lines_up() => continue,
                        Outcome::Yielded | Outcome::Cancelled
                            if repair && !cancel.is_cancelled() =>
                        {
                            return run.stop(module);
                        }
                        Outcome::Yielded => {
                            run.doing(Doing::Idle);
                            break;
                        }
                        Outcome::Held(until) => {
                            // Another holder can take over during retry backoff.
                            refused_until = prior_refusal.filter(|&expiry| expiry == until);
                            let mut deadline = started + Duration::from_millis(until.0 - now.0);
                            if let Some((prior, end)) = previous
                                && prior == until
                            {
                                deadline = deadline.min(end);
                            } else if report_wait {
                                report(&format!(
                                    "waiting for {} until {} (Unix milliseconds)",
                                    worker.name(),
                                    until.0
                                ));
                            }
                            held = Some((until, deadline));
                            run.doing(Doing::Waiting(if refused_until.is_some() {
                                MODEL_REFUSED
                            } else {
                                "another process holds the step"
                            }));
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
                                    pending(&report, worker.name(), MODEL_REFUSED, failures, &advice);
                                    return;
                                } else {
                                    overdue_secs = 1;
                                },
                                _ = sleep_until(deadline) => {},
                            }
                            continue;
                        }
                        Outcome::TimedOut => ("ran out of time before a model call", false),
                        Outcome::Cancelled => return,
                        Outcome::Halted(_) => {
                            report(&format!(
                                "{} stopped after three consecutive give-ups. Open the session again to retry with new work.",
                                worker.name()
                            ));
                            return run.stop(module);
                        }
                        // The seat counts unreadable answers through to give-up.
                        Outcome::Unreadable => ("unreadable answer", false),
                        // Leave a refused request pending rather than holding up exit.
                        Outcome::ModelRefused(_, until) => {
                            refused_until = Some(until);
                            (MODEL_REFUSED, true)
                        }
                        // A deferred probe cannot certify an exhausted worker as healthy.
                        Outcome::BudgetDeferred(_) if repair => return run.stop(module),
                        Outcome::BudgetDeferred(psys_types::BudgetStop::Busy) => {
                            ("background model busy", false)
                        }
                        // Asked again like any other step. Nobody waits for it at the end.
                        Outcome::BudgetDeferred(psys_types::BudgetStop::Retries) => {
                            ("paused after repeated failures", true)
                        }
                        // Only a limit that the product set itself can say this.
                        Outcome::BudgetDeferred(_) => ("held back by the product's limit", true),
                        Outcome::LocalPolicyBlock => {
                            // Keep the foreground session available. Wait for new work
                            // instead of scheduling a provider retry for this request.
                            report(&format!(
                                "{} stopped by local policy (local_policy_block). Leaving work pending.",
                                worker.name()
                            ));
                            run.doing(Doing::Waiting("blocked by local policy"));
                            break;
                        }
                        // Nobody waits for a model that this conversation outlives.
                        Outcome::ModelFailed(_) => (MODEL_UNAVAILABLE, outlive_outage),
                        // Waiting for a limit to pass must not hold up exit.
                        Outcome::ModelLater { after_ms } => {
                            asked = Duration::from_millis(after_ms);
                            ("model busy", true)
                        }
                        Outcome::Worker(_) => ("worker could not select work", false),
                        Outcome::Unsure(_) => ("engine storage could not confirm the step", false),
                        // Ask for fresh work, never replay a rejected or uncertain write.
                        Outcome::Refused(reason)
                        | Outcome::Committed(Committed::Refused(reason)) => match reason {
                            Refusal::Stopped => return run.stop(module),
                            Refusal::Changed
                            | Refusal::NotHeld
                            | Refusal::Withdrawn
                            | Refusal::NotAllowed
                            | Refusal::Invalid => ("step refused", false),
                        },
                    };
                    run.doing(Doing::Waiting(reason));
                    // A failed probe leaves the exhausted streak intact, even for
                    // failures that would normally count only against a seat claim.
                    if repair {
                        return run.stop(cause);
                    }
                    // Unreadable and refused answers retain a counted seat claim.
                    // Connection and selection failures have no such receipt.
                    // A withdrawn or superseded proposal also needs a fresh
                    // selection. It says nothing about engine availability.
                    // Neither does a provider that only names a time to wait,
                    // so a short rate limit never ends the person's turn.
                    let outlived =
                        outlive_outage && matches!(result.outcome, Outcome::ModelFailed(_));
                    if !outlived
                        && !matches!(
                            result.outcome,
                            Outcome::Unreadable
                                | Outcome::ModelRefused(..)
                                | Outcome::ModelLater { .. }
                                | Outcome::BudgetDeferred(_)
                                | Outcome::Refused(
                                    Refusal::Changed | Refusal::NotHeld | Refusal::Withdrawn
                                )
                                | Outcome::Committed(Committed::Refused(
                                    Refusal::Changed | Refusal::NotHeld | Refusal::Withdrawn
                                ))
                        )
                    {
                        // The run counts failures of a whole part. One of several workers
                        // counts its own, or it would end the others.
                        let attempts =
                            if let Some(live) = live.filter(|_| run.running.alone(&module)) {
                                match live
                                    .worker_progress(module.clone(), Err(cause.clone()))
                                    .await
                                {
                                    Ok(attempts) => attempts,
                                    Err(_) => return run.stop(Module::Mnemosyne),
                                }
                            } else {
                                failures.saturating_add(1)
                            };
                        if attempts >= MAX_FAILURES {
                            return run.stop(cause);
                        }
                        failures = attempts - 1;
                    }
                    if failures == 0 {
                        report(&format!(
                            "{} could not finish its step ({reason}). Will ask again.{}",
                            worker.name(),
                            about_model(reason, &advice)
                        ));
                    }
                    let delay = Duration::from_secs((1 << failures.min(6)).min(60)).max(asked);
                    failures = failures.saturating_add(1);
                    run.activities.update(&run.name, |a| a.failures = failures);
                    // Wakes coalesce during backoff. Only shutdown may cut it short.
                    tokio::select! {
                        _ = cancel.cancelled() => return,
                        _ = async { while wakes.changed().await.is_ok() { overdue_secs = 1; } },
                            if report_wait && stop_on_close => {
                            pending(&report, worker.name(), reason, failures, &advice);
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
        };
        let health = self.live.as_ref().map(Live::health);
        self.jobs.push(rt.spawn(async move {
            // Stop independently of the event reader. Let an in-flight driver
            // release its claim and account for usage after signalling cancellation.
            tokio::pin!(job);
            let unhealthy = async {
                match &health {
                    Some(health) => drop(health.stopped().await),
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                biased;
                _ = all.cancelled() => {}
                () = unhealthy => all.cancel(),
                () = &mut job => return,
            }
            cancel.cancel();
            job.await;
        }));
    }

    /// Waits at the end for something that runs beside the workers and is no part of the run's
    /// health. It has to end by itself once [`Self::cancel`] is set or every sender of
    /// [`Self::wake`] is gone.
    pub fn beside(&mut self, job: JoinHandle<()>) {
        self.jobs.push(job);
    }

    /// Wait for the workers if asked to, otherwise stop them. Call this before
    /// the runtime ends so that each one releases its claim.
    pub async fn finish(self, interrupted: bool) {
        if !self.wait || interrupted {
            self.cancel.cancel();
        }
        let report = self.report;
        drop(self.wake);
        for job in self.jobs {
            if job.await.is_err() {
                report("background worker stopped unexpectedly");
            }
        }
    }
}
