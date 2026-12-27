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
    path::Path,
    sync::{Arc, Mutex},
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
    pub failures: u64,
}

impl Totals {
    fn add(&mut self, charge: Charge, failed: bool) {
        self.calls = self.calls.saturating_add(1);
        self.tokens = self.tokens.saturating_add(charge.tokens);
        self.cost_micros = self
            .cost_micros
            .saturating_add(charge.cost_micros.unwrap_or(0));
        self.incomplete |= charge.incomplete;
        self.unknown_cost |= charge.cost_micros.is_none();
        self.failures = if failed {
            self.failures.saturating_add(1)
        } else {
            0
        };
    }
}

#[derive(Serialize, Deserialize)]
enum Record {
    Started(Task),
    Receipt {
        task: Task,
        charge: Charge,
        failed: bool,
    },
}

struct Ledger {
    file: File,
    tasks: BTreeMap<Task, Totals>,
    background: Totals,
    pending: Option<Task>,
    uncertain: bool,
}

impl Ledger {
    fn apply(&mut self, record: Record) -> io::Result<()> {
        match record {
            Record::Started(task) if task != Task::Foreground && self.pending.is_none() => {
                self.pending = Some(task);
            }
            Record::Receipt {
                task,
                charge,
                failed,
            } => {
                if task != Task::Foreground {
                    if self.pending != Some(task) {
                        return Err(io::ErrorKind::InvalidData.into());
                    }
                    self.pending = None;
                    self.background.add(charge, failed);
                }
                self.tasks.entry(task).or_default().add(charge, failed);
            }
            _ => return Err(io::ErrorKind::InvalidData.into()),
        }
        Ok(())
    }

    fn append(&mut self, record: Record) -> io::Result<()> {
        let mut bytes = serde_json::to_vec(&record)?;
        bytes.push(b'\n');
        self.file.write_all(&bytes)?;
        self.file.sync_data()?;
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
        if self
            .tasks
            .get(&task)
            .is_some_and(|t| t.failures > limits.retries)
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
            pending: None,
            uncertain: false,
        };
        let mut reader = BufReader::new(ledger.file.try_clone()?);
        let mut line = String::new();
        while reader.read_line(&mut line)? != 0 {
            if !line.ends_with('\n') {
                return Err(io::ErrorKind::InvalidData.into());
            }
            ledger.apply(serde_json::from_str(&line)?)?;
            line.clear();
        }
        ledger.uncertain = ledger.pending.is_some();
        Ok(Self {
            limits,
            ledger: Mutex::new(ledger),
        })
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
        if task != Task::Foreground {
            let mut ledger = self.ledger.lock().unwrap();
            ledger.admit(task, self.limits)?;
            if ledger.append(Record::Started(task)).is_err() {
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
    pub fn finish(self, charge: Charge, failed: bool) {
        let mut ledger = self.budget.ledger.lock().unwrap();
        if ledger
            .append(Record::Receipt {
                task: self.task,
                charge,
                failed,
            })
            .is_err()
        {
            ledger.uncertain = true;
        }
    }
}
