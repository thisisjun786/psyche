// SPDX-License-Identifier: AGPL-3.0-only
//! What one session sends, counted in memory. No amount of use refuses a send. Only a task that
//! keeps failing is held back for a while, so a broken route never ends in an endless loop.
//! The lasting record of every send is its receipt.
use psys_outlets::budget::{Allowance, Charge, Completion, Deferred, Settle, Task};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

/// Additional attempts after consecutive failures in one task, unless the host chooses.
pub const RETRIES: u64 = 2;

/// How long a task that kept failing rests. One send then finds out whether it works again.
pub const REST: Duration = Duration::from_secs(15 * 60);

#[derive(Clone, Copy, Default, Debug)]
pub struct Totals {
    pub tokens: u64,
    pub cost_micros: u64,
    pub calls: u64,
    pub incomplete: bool,
    pub unknown_cost: bool,
}

impl Totals {
    fn count_call(&mut self) {
        self.calls = self.calls.saturating_add(1);
    }

    fn add_usage(&mut self, charge: Charge) {
        self.tokens = self.tokens.saturating_add(charge.tokens);
        self.cost_micros = self
            .cost_micros
            .saturating_add(charge.cost_micros.unwrap_or(0));
        self.incomplete |= charge.incomplete;
        self.unknown_cost |= charge.cost_micros.is_none();
    }
}

/// Failures in a row, and when the last one was.
#[derive(Clone, Copy)]
struct Streak {
    failures: u64,
    last: Instant,
}

#[derive(Default)]
struct Counts {
    tasks: BTreeMap<Task, Totals>,
    /// A judgment, one send of the spaces, one summary and one of other background work may be
    /// out at the same time. The spaces wait for each other in a line of their own. The
    /// conversation needs its summary to go on, so no memory work stands in its way.
    judging: bool,
    living: bool,
    summing: bool,
    working: bool,
    streaks: BTreeMap<Task, Streak>,
    /// The sends whose late price is counted.
    settled: BTreeSet<String>,
}

impl Counts {
    fn slot(&mut self, task: Task) -> Option<&mut bool> {
        match task {
            Task::Foreground => None,
            Task::Judgment => Some(&mut self.judging),
            Task::World => Some(&mut self.living),
            Task::Summary => Some(&mut self.summing),
            Task::Memory | Task::Periodic => Some(&mut self.working),
        }
    }
}

pub struct Meter {
    retries: u64,
    counts: Mutex<Counts>,
}

impl Default for Meter {
    fn default() -> Self {
        Self::new(RETRIES)
    }
}

impl Meter {
    /// `retries` is the number of additional attempts after consecutive failures in one task.
    #[must_use]
    pub fn new(retries: u64) -> Self {
        Self {
            retries,
            counts: Mutex::default(),
        }
    }

    fn counts(&self) -> MutexGuard<'_, Counts> {
        self.counts.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Count what a send cost whose answer came long after it, such as a delayed batch. No call
    /// is counted here. `send` names the send, and telling its price again changes nothing.
    /// Returns whether it was new.
    pub fn settle_late(&self, task: Task, send: String, charge: Charge) -> bool {
        let mut counts = self.counts();
        let new = counts.settled.insert(send);
        if new {
            counts.tasks.entry(task).or_default().add_usage(charge);
        }
        new
    }

    /// Whether [`Self::settle_late`] knows the price of this send.
    pub fn is_settled(&self, send: &str) -> bool {
        self.counts().settled.contains(send)
    }

    /// What this task used since the process began.
    pub fn totals(&self, task: Task) -> Totals {
        self.counts().tasks.get(&task).copied().unwrap_or_default()
    }

    /// # Errors
    /// [`Deferred::Busy`] while another send has the place, and [`Deferred::Retries`] while a
    /// task rests that failed too often in a row. The conversation itself is never deferred.
    pub fn begin(self: &Arc<Self>, task: Task) -> Result<Permit, Deferred> {
        self.begin_at(task, Instant::now())
    }

    fn begin_at(self: &Arc<Self>, task: Task, now: Instant) -> Result<Permit, Deferred> {
        let mut counts = self.counts();
        // The judgment gateway counts its own failures. Deferring here would hide a lasting
        // outage and keep judgments off after it ends.
        let resting = task != Task::Judgment
            && counts.streaks.get(&task).is_some_and(|streak| {
                streak.failures > self.retries && now.saturating_duration_since(streak.last) < REST
            });
        if let Some(taken) = counts.slot(task) {
            if *taken {
                return Err(Deferred::Busy);
            }
            if resting {
                return Err(Deferred::Retries);
            }
            *taken = true;
        }
        drop(counts);
        Ok(Permit {
            meter: self.clone(),
            task,
            open: true,
        })
    }
}

/// One send. Dropping it without an outcome counts it as interrupted, with an unknown charge.
#[must_use = "settle the send, including cancellation, to count what it used"]
pub struct Permit {
    meter: Arc<Meter>,
    task: Task,
    open: bool,
}

impl Permit {
    pub fn finish(self, charge: Charge, completion: Completion) {
        self.finish_at(charge, completion, Instant::now());
    }

    fn finish_at(mut self, charge: Charge, completion: Completion, now: Instant) {
        self.settle_at(charge, completion, now);
    }

    fn settle_at(&mut self, charge: Charge, completion: Completion, now: Instant) {
        if !std::mem::take(&mut self.open) {
            return;
        }
        let mut counts = self.meter.counts();
        let totals = counts.tasks.entry(self.task).or_default();
        totals.count_call();
        totals.add_usage(charge);
        let Some(taken) = counts.slot(self.task) else {
            return;
        };
        *taken = false;
        match completion {
            Completion::Failed => {
                let streak = counts.streaks.entry(self.task).or_insert(Streak {
                    failures: 0,
                    last: now,
                });
                streak.failures = streak.failures.saturating_add(1);
                streak.last = now;
            }
            Completion::Completed => {
                counts.streaks.remove(&self.task);
            }
            Completion::Interrupted => {}
        }
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        let unknown = Charge {
            incomplete: true,
            ..Charge::default()
        };
        self.settle_at(unknown, Completion::Interrupted, Instant::now());
    }
}

impl Allowance for Meter {
    fn admit(self: Arc<Self>, task: Task) -> Result<Box<dyn Settle>, Deferred> {
        Ok(Box::new(self.begin(task)?))
    }
}

impl Settle for Permit {
    fn settle(self: Box<Self>, charge: Charge, completion: Completion) {
        self.finish(charge, completion);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_task_that_keeps_failing_rests_and_then_one_send_finds_out() {
        let meter = Arc::new(Meter::new(1));
        let start = Instant::now();
        let send = |end, at| {
            let permit = meter.begin_at(Task::Memory, at)?;
            permit.finish_at(Charge::default(), end, at);
            Ok::<_, Deferred>(())
        };
        // An interruption says nothing about the route.
        for end in [
            Completion::Failed,
            Completion::Interrupted,
            Completion::Failed,
        ] {
            send(end, start).unwrap();
        }
        let soon = start + REST - Duration::from_secs(1);
        assert_eq!(send(Completion::Completed, soon), Err(Deferred::Retries));
        // Other work goes on, and so does the conversation.
        for task in [Task::World, Task::Judgment, Task::Foreground] {
            drop(meter.begin_at(task, soon).unwrap());
        }
        let later = start + REST;
        send(Completion::Failed, later).unwrap();
        assert_eq!(send(Completion::Completed, later), Err(Deferred::Retries));
        send(Completion::Completed, later + REST).unwrap();
        // It works again, so the next failure is the first one.
        send(Completion::Failed, later + REST).unwrap();
        send(Completion::Failed, later + REST).unwrap();
        assert_eq!(
            send(Completion::Failed, later + REST),
            Err(Deferred::Retries)
        );
    }
}
