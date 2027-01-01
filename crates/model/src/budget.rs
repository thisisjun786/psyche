// SPDX-License-Identifier: AGPL-3.0-only
//! One core-owned session ledger. Record admission before the send and
//! reconcile on stream drop. No inputs, identities or answers enter the file.
use psys_outlets::budget::{Allowance, Charge, Completion, Deferred, Settle, Task};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{self, BufRead, BufReader, Write},
    num::NonZeroU64,
    path::Path,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy)]
pub struct Limits {
    /// Fixed UTC windows. None keeps the same limits for the whole session.
    pub window_seconds: Option<NonZeroU64>,
    pub tokens: u64,
    pub cost_micros: Option<u64>,
    /// Total background sends, including retries and judgment chunks.
    pub calls: u64,
    /// Additional attempts after consecutive failures in one task class.
    pub retries: u64,
}

impl Limits {
    fn share(self, task: Task) -> Self {
        let split = |n: u64| {
            if task == Task::Judgment {
                n.div_ceil(2)
            } else {
                n / 2
            }
        };
        Self {
            calls: split(self.calls),
            tokens: split(self.tokens),
            cost_micros: self.cost_micros.map(split),
            ..self
        }
    }
}

#[derive(Clone, Copy, Default, Debug)]
pub struct Totals {
    pub tokens: u64,
    pub cost_micros: u64,
    pub calls: u64,
    pub incomplete: bool,
    pub unknown_cost: bool,
}

impl Totals {
    fn check(self, limits: Limits) -> Result<(), Deferred> {
        if self.tokens >= limits.tokens {
            return Err(Deferred::Tokens);
        }
        if limits
            .cost_micros
            .is_some_and(|cap| self.unknown_cost || self.cost_micros >= cap)
        {
            return Err(Deferred::Cost);
        }
        if self.calls >= limits.calls {
            return Err(Deferred::Calls);
        }
        Ok(())
    }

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

#[derive(Serialize, Deserialize)]
enum Record {
    Started {
        task: Task,
        at: u64,
    },
    Receipt {
        task: Task,
        charge: Charge,
        completion: Completion,
    },
    /// What an earlier send cost, known only after its receipt.
    Late {
        task: Task,
        at: u64,
        /// Names the send without saying what it was.
        send: String,
        charge: Charge,
    },
}

/// Only typed admissions and receipts can enter a recovery set. Keep their
/// order, including any last admission that has no settlement after a crash.
#[derive(Serialize, Deserialize)]
pub struct Snapshot(Vec<Record>);

impl Snapshot {
    /// Read a locked ledger without opening a new budget or repairing its tail.
    pub fn read(mut input: impl BufRead) -> io::Result<Self> {
        let mut records = Vec::new();
        let mut line = Vec::new();
        while input.read_until(b'\n', &mut line)? != 0 {
            let bytes = line.strip_suffix(b"\n").ok_or(io::ErrorKind::InvalidData)?;
            let record: Record = serde_json::from_slice(bytes)?;
            if serde_json::to_vec(&record)? != bytes {
                return Err(io::ErrorKind::InvalidData.into());
            }
            records.push(record);
            line.clear();
        }
        Ok(Self(records))
    }

    pub fn write_to(&self, mut output: impl Write) -> io::Result<()> {
        for record in &self.0 {
            serde_json::to_writer(&mut output, record)?;
            output.write_all(b"\n")?;
        }
        Ok(())
    }
}

#[derive(Default)]
struct Slot {
    /// The task and its admission window survive a rollover until settlement.
    pending: Option<(Task, u64)>,
    /// A start without a receipt at the end of replay has no live permit.
    recovered: bool,
    used: Totals,
}

struct Ledger {
    file: File,
    tasks: BTreeMap<Task, Totals>,
    total: Totals,
    worker: Slot,
    judgment: Slot,
    reserved: bool,
    failures: BTreeMap<Task, u64>,
    /// The sends whose late price is counted.
    settled: BTreeSet<String>,
    window_seconds: Option<NonZeroU64>,
    window: u64,
    writable: bool,
    uncertain: bool,
}

impl Ledger {
    fn advance(&mut self, at: u64) {
        if let Some(seconds) = self.window_seconds {
            let window = at / seconds;
            if window > self.window {
                self.window = window;
                self.total = Totals::default();
                self.worker.used = Totals::default();
                self.judgment.used = Totals::default();
                self.failures.clear();
            }
        }
    }

    fn slot(&mut self, task: Task) -> &mut Slot {
        if task == Task::Judgment {
            &mut self.judgment
        } else {
            &mut self.worker
        }
    }

    fn apply(&mut self, record: Record) -> io::Result<()> {
        match record {
            Record::Started { task, at }
                if task != Task::Foreground && self.slot(task).pending.is_none() =>
            {
                self.advance(at);
                self.slot(task).pending = Some((task, self.window));
                self.slot(task).used.count_call();
                self.total.count_call();
            }
            Record::Receipt {
                task,
                charge,
                completion,
            } => {
                if task != Task::Foreground {
                    let slot = self.slot(task);
                    let (started, window) = slot.pending.ok_or(io::ErrorKind::InvalidData)?;
                    if started != task {
                        return Err(io::ErrorKind::InvalidData.into());
                    }
                    slot.pending = None;
                    slot.recovered = false;
                    if window == self.window {
                        self.slot(task).used.add_usage(charge);
                        self.total.add_usage(charge);
                        let failures = self.failures.entry(task).or_default();
                        match completion {
                            Completion::Failed => *failures = failures.saturating_add(1),
                            Completion::Completed => *failures = 0,
                            Completion::Interrupted => {}
                        }
                    }
                }
                let lifetime = self.tasks.entry(task).or_default();
                lifetime.count_call();
                lifetime.add_usage(charge);
            }
            Record::Late {
                task,
                at,
                send,
                charge,
            } => {
                if !self.settled.insert(send) {
                    return Ok(());
                }
                self.advance(at);
                if task != Task::Foreground {
                    self.slot(task).used.add_usage(charge);
                    self.total.add_usage(charge);
                }
                self.tasks.entry(task).or_default().add_usage(charge);
            }
            _ => return Err(io::ErrorKind::InvalidData.into()),
        }
        Ok(())
    }

    fn append(&mut self, record: Record) -> io::Result<()> {
        let mut bytes = serde_json::to_vec(&record)?;
        bytes.push(b'\n');
        if self.writable
            && let Err(error) = self
                .file
                .write_all(&bytes)
                .and_then(|_| self.file.sync_data())
        {
            self.writable = false;
            self.uncertain = true;
            return Err(error);
        }
        self.apply(record)
    }

    fn admit(&mut self, task: Task, at: u64, limits: Limits) -> Result<(), Deferred> {
        // With a shared allowance or a monetary ceiling an unconfirmed charge
        // can affect both slots. Otherwise only its own share is unavailable.
        if self.uncertain
            || self.slot(task).recovered
            || ((!self.reserved || limits.cost_micros.is_some())
                && (self.worker.recovered || self.judgment.recovered))
        {
            return Err(Deferred::Unconfirmed);
        }
        if self.slot(task).pending.is_some() {
            return Err(Deferred::Busy);
        }
        self.advance(at);
        // A final receipt can exceed its share. Always check the session ceiling
        // too, including unknown costs and sends made before the route was bound.
        self.total.check(limits)?;
        if self.reserved || task == Task::Judgment {
            self.slot(task).used.check(limits.share(task))?;
        }
        // The judgment gateway counts its own failures. Deferring here would
        // hide a lasting outage and keep judgments off after it ends.
        if task != Task::Judgment
            && self
                .failures
                .get(&task)
                .is_some_and(|&n| n > limits.retries)
        {
            return Err(Deferred::Retries);
        }
        Ok(())
    }
}

pub struct Budget {
    limits: Limits,
    ledger: Mutex<Ledger>,
}

impl Budget {
    /// The host supplies an owner- and session-specific file in a private directory.
    /// A crash between admission and settlement holds the affected slot until
    /// reconciliation. A shared or cost-capped allowance holds both slots.
    pub fn open(path: &Path, limits: Limits) -> io::Result<Self> {
        let mut options = File::options();
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.create(true).read(true).append(true).open(path)?;
        file.try_lock()?;
        #[cfg(unix)]
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            File::open(parent)?.sync_all()?;
        }
        let mut ledger = Ledger {
            file,
            tasks: BTreeMap::new(),
            total: Totals::default(),
            worker: Slot::default(),
            judgment: Slot::default(),
            reserved: false,
            failures: BTreeMap::new(),
            settled: BTreeSet::new(),
            window_seconds: limits.window_seconds,
            window: 0,
            writable: true,
            uncertain: false,
        };
        let mut reader = BufReader::new(ledger.file.try_clone()?);
        let mut line = Vec::new();
        while reader.read_until(b'\n', &mut line)? != 0 {
            if !line.ends_with(b"\n") {
                // Preserve the fragment for reconciliation, keeping new foreground
                // receipts on separate lines. The marker remains invalid on replay.
                ledger.uncertain = true;
                ledger.writable = ledger
                    .file
                    .write_all(b" [torn]\n")
                    .and_then(|_| ledger.file.sync_data())
                    .is_ok();
                break;
            }
            match serde_json::from_slice(&line) {
                Ok(record) => ledger.uncertain |= ledger.apply(record).is_err(),
                Err(_) => ledger.uncertain = true,
            }
            line.clear();
        }
        ledger.worker.recovered = ledger.worker.pending.is_some();
        ledger.judgment.recovered = ledger.judgment.pending.is_some();
        Ok(Self {
            limits,
            ledger: Mutex::new(ledger),
        })
    }

    /// Apply a confirmed outcome to a send left open by a previous process.
    /// The host must establish the outcome before calling this. A missing,
    /// mismatched or still-live send never receives a receipt.
    pub fn reconcile(
        &self,
        task: Task,
        charge: Charge,
        completion: Completion,
    ) -> io::Result<bool> {
        let mut ledger = self.ledger.lock().unwrap();
        if ledger.uncertain {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let slot = ledger.slot(task);
        if !slot.recovered || slot.pending.is_none_or(|(started, _)| started != task) {
            return Ok(false);
        }
        ledger.append(Record::Receipt {
            task,
            charge,
            completion,
        })?;
        Ok(true)
    }

    /// Count what a send cost whose receipt came before its price, such as a delayed batch. It
    /// is spent already, so nothing is admitted here and no call is counted. It weighs on the
    /// window in which it became known. `send` is a digest that names the send, and telling its
    /// price again, as after a crash, changes nothing.
    pub fn settle_late(&self, task: Task, send: String, charge: Charge) {
        let at = SystemTime::now().duration_since(UNIX_EPOCH);
        let at = at.unwrap_or_default().as_secs();
        let mut ledger = self.ledger.lock().unwrap();
        if ledger.settled.contains(&send) {
            return;
        }
        let record = Record::Late {
            task,
            at,
            send,
            charge,
        };
        if ledger.append(record).is_err() {
            ledger.uncertain = true;
        }
    }

    /// Whether [`Self::settle_late`] knows the price of this send.
    pub fn is_settled(&self, send: &str) -> bool {
        self.ledger.lock().unwrap().settled.contains(send)
    }

    /// Bind the judgment route before starting workers. Reserve half of each
    /// window's calls, tokens and optional cost for judgments (rounding up).
    /// Without a route, ordinary workers retain the full session allowance.
    /// Rebinding after a restart or for another snapshot never resets usage.
    pub fn reserve_judgments(&self) {
        self.ledger.lock().unwrap().reserved = true;
    }

    /// Stop counting the consecutive failures of this task before now, because a
    /// person asked for it again. Calls, tokens and cost stay as they were used.
    pub fn ask_anew(&self, task: Task) {
        self.ledger.lock().unwrap().failures.remove(&task);
    }

    pub fn window_seconds(&self) -> Option<NonZeroU64> {
        self.limits.window_seconds
    }

    pub fn totals(&self, task: Task) -> Totals {
        self.ledger
            .lock()
            .unwrap()
            .tasks
            .get(&task)
            .copied()
            .unwrap_or_default()
    }

    /// One judgment and one other background send may be outstanding together.
    /// Each reserves a call against the shared limit before sending.
    pub fn begin(self: &Arc<Self>, task: Task) -> Result<Permit, Deferred> {
        let at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        self.begin_at(task, at)
    }

    fn begin_at(self: &Arc<Self>, task: Task, at: u64) -> Result<Permit, Deferred> {
        if task != Task::Foreground {
            let mut ledger = self.ledger.lock().unwrap();
            ledger.admit(task, at, self.limits)?;
            if ledger.append(Record::Started { task, at }).is_err() {
                ledger.uncertain = true;
                return Err(Deferred::Unconfirmed);
            }
        }
        Ok(Permit {
            budget: self.clone(),
            task,
        })
    }
}

#[must_use = "settle the send, including cancellation, to release its slot"]
pub struct Permit {
    budget: Arc<Budget>,
    task: Task,
}

impl Permit {
    pub fn finish(self, charge: Charge, completion: Completion) {
        let mut ledger = self.budget.ledger.lock().unwrap();
        if ledger
            .append(Record::Receipt {
                task: self.task,
                charge,
                completion,
            })
            .is_err()
        {
            ledger.uncertain = true;
        }
    }
}

impl Allowance for Budget {
    fn reserve_judgments(&self) {
        self.reserve_judgments();
    }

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
    fn late_failure_stays_in_its_admission_window_even_after_replay() {
        let path = std::env::temp_dir().join(format!("late-budget-{}", std::process::id()));
        let limits = Limits {
            tokens: 10,
            cost_micros: Some(10),
            calls: 2,
            retries: 0,
            window_seconds: NonZeroU64::new(60),
        };
        let open = || Arc::new(Budget::open(&path, limits).unwrap());
        let budget = open();
        let memory = budget.begin_at(Task::Memory, 59).unwrap();
        let judgment = budget.begin_at(Task::Judgment, 60).unwrap();
        let charge = Charge {
            tokens: 1,
            cost_micros: Some(1),
            incomplete: false,
        };
        judgment.finish(charge, Completion::Completed);
        memory.finish(
            Charge {
                tokens: 10,
                cost_micros: None,
                incomplete: true,
            },
            Completion::Failed,
        );
        drop(budget);

        let resumed = open();
        let prior = resumed.totals(Task::Memory);
        assert_eq!((prior.calls, prior.tokens), (1, 10));
        assert!(prior.unknown_cost && prior.incomplete);
        let next = resumed.begin_at(Task::Memory, 61).unwrap();
        assert_eq!(
            resumed.begin_at(Task::Judgment, 61).err(),
            Some(Deferred::Calls)
        );
        next.finish(charge, Completion::Completed);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn judgment_allowance_renews_while_an_older_judgment_is_pending() {
        let path = std::env::temp_dir().join(format!("judgment-window-{}", std::process::id()));
        let limits = Limits {
            tokens: 10,
            cost_micros: None,
            calls: 64,
            retries: 0,
            window_seconds: NonZeroU64::new(60),
        };
        let open = || Arc::new(Budget::open(&path, limits).unwrap());
        let budget = open();
        let last = budget.begin_at(Task::Judgment, 59).unwrap();
        let memory = budget.begin_at(Task::Memory, 60).unwrap();
        assert_eq!(
            budget.begin_at(Task::Judgment, 60).err(),
            Some(Deferred::Busy)
        );
        last.finish(Charge::default(), Completion::Interrupted);
        memory.finish(Charge::default(), Completion::Completed);
        for _ in 0..32 {
            budget
                .begin_at(Task::Judgment, 61)
                .unwrap()
                .finish(Charge::default(), Completion::Interrupted);
        }
        drop(budget);
        let resumed = open();
        assert_eq!(
            resumed.begin_at(Task::Judgment, 119).err(),
            Some(Deferred::Calls)
        );
        resumed
            .begin_at(Task::Judgment, 120)
            .unwrap()
            .finish(Charge::default(), Completion::Completed);
        assert_eq!(resumed.totals(Task::Judgment).calls, 34);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn only_a_new_window_restores_credit_and_interruptions_preserve_the_retry_count() {
        let path = std::env::temp_dir().join(format!("session-window-{}", std::process::id()));
        let limits = Limits {
            tokens: 10,
            cost_micros: None,
            calls: 10,
            retries: 1,
            window_seconds: NonZeroU64::new(60),
        };
        let open = || Arc::new(Budget::open(&path, limits).unwrap());
        let budget = open();
        let charge = Charge {
            tokens: 2,
            ..Charge::default()
        };
        for end in [
            Completion::Failed,
            Completion::Interrupted,
            Completion::Failed,
        ] {
            budget
                .begin_at(Task::Memory, 61)
                .unwrap()
                .finish(charge, end);
        }
        assert_eq!(
            budget.begin_at(Task::Memory, 65).err(),
            Some(Deferred::Retries)
        );
        // Asking anew forgives the failures of this task and no use.
        let again = |task| {
            budget.ask_anew(task);
            budget
                .ledger
                .lock()
                .unwrap()
                .admit(Task::Memory, 65, limits)
        };
        assert_eq!(again(Task::Summary), Err(Deferred::Retries));
        assert_eq!(again(Task::Memory), Ok(()));
        assert_eq!(budget.totals(Task::Memory).calls, 3);
        budget.begin_at(Task::Summary, 100).unwrap().finish(
            Charge {
                tokens: 4,
                ..charge
            },
            Completion::Completed,
        );
        drop(budget);
        let resumed = open();
        for time in [119, 15] {
            assert_eq!(
                resumed.begin_at(Task::Memory, time).err(),
                Some(Deferred::Tokens)
            );
        }
        resumed
            .begin_at(Task::Memory, 120)
            .unwrap()
            .finish(charge, Completion::Completed);
        assert_eq!(resumed.totals(Task::Memory).tokens, 8);
        std::fs::remove_file(path).unwrap();
    }
}
