// SPDX-License-Identifier: MIT
//! One core-owned session ledger. Record admission before the send and
//! reconcile on stream drop. No inputs, identities or answers enter the file.
mod charge;
pub use charge::Charge;
pub use psyche_types::BudgetStop as Deferred;

use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, BufRead, BufReader, Write},
    num::NonZeroU64,
    path::Path,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Task {
    Foreground,
    Memory,
    World,
    Periodic,
    Summary,
    Judgment,
}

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

#[derive(Clone, Copy, Default, Debug)]
pub struct Totals {
    pub tokens: u64,
    pub cost_micros: u64,
    pub calls: u64,
    pub incomplete: bool,
    pub unknown_cost: bool,
}

impl Totals {
    fn add(&mut self, charge: Charge) {
        self.calls = self.calls.saturating_add(1);
        self.tokens = self.tokens.saturating_add(charge.tokens);
        self.cost_micros = self
            .cost_micros
            .saturating_add(charge.cost_micros.unwrap_or(0));
        self.incomplete |= charge.incomplete;
        self.unknown_cost |= charge.cost_micros.is_none();
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub enum Completion {
    Completed,
    Failed,
    Interrupted,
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

struct Ledger {
    file: File,
    tasks: BTreeMap<Task, Totals>,
    background: Totals,
    failures: BTreeMap<Task, u64>,
    window_seconds: Option<NonZeroU64>,
    window: u64,
    writable: bool,
    pending: Option<Task>,
    uncertain: bool,
}

impl Ledger {
    fn advance(&mut self, at: u64) {
        if let Some(seconds) = self.window_seconds {
            let window = at / seconds;
            if window > self.window {
                self.window = window;
                self.background = Totals::default();
                self.failures.clear();
            }
        }
    }

    fn apply(&mut self, record: Record) -> io::Result<()> {
        match record {
            Record::Started { task, at } if task != Task::Foreground && self.pending.is_none() => {
                self.advance(at);
                self.pending = Some(task);
            }
            Record::Receipt {
                task,
                charge,
                completion,
            } => {
                if task != Task::Foreground {
                    if self.pending != Some(task) {
                        return Err(io::ErrorKind::InvalidData.into());
                    }
                    self.pending = None;
                    self.background.add(charge);
                    let failures = self.failures.entry(task).or_default();
                    match completion {
                        Completion::Failed => *failures = failures.saturating_add(1),
                        Completion::Completed => *failures = 0,
                        Completion::Interrupted => {}
                    }
                }
                self.tasks.entry(task).or_default().add(charge);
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

    fn admit(&self, task: Task, limits: Limits) -> Result<(), Deferred> {
        let used = self.background;
        if self.uncertain {
            return Err(Deferred::Unconfirmed);
        }
        if self.pending.is_some() {
            return Err(Deferred::Busy);
        }
        if used.tokens >= limits.tokens {
            return Err(Deferred::Tokens);
        }
        if limits
            .cost_micros
            .is_some_and(|cap| used.unknown_cost || used.cost_micros >= cap)
        {
            return Err(Deferred::Cost);
        }
        if used.calls >= limits.calls {
            return Err(Deferred::Calls);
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
    /// A crash between admission and settlement requires reconciliation before
    /// any more background work. Foreground and stop handling remain independent.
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
            background: Totals::default(),
            failures: BTreeMap::new(),
            window_seconds: limits.window_seconds,
            window: 0,
            writable: true,
            pending: None,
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
        ledger.uncertain |= ledger.pending.is_some();
        Ok(Self {
            limits,
            ledger: Mutex::new(ledger),
        })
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

    /// At most one unpriced background send may be outstanding. The check
    /// and durable admission are atomic with respect to all other workers.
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
            if ledger.pending.is_none() {
                ledger.advance(at);
            }
            ledger.admit(task, self.limits)?;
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

#[must_use = "settle the send, including cancellation, before another background admission"]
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

#[cfg(test)]
mod tests {
    use super::*;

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
