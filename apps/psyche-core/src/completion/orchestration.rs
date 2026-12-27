// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Schedule local file work. Only the coordinator can publish checked outputs.
use super::{Dispatch, Ledger, Output, Part, Receipt, Records, Result, Step, digest, ledger::Log};
use psyche_types::Cancel;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};
use tempfile::TempDir;
use tokio::task::JoinSet;

/// A host-authorized goal. Declaration order is independent of execution order.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Goal {
    pub steps: Vec<Step>,
}

impl Goal {
    /// Split a report into reviews and a final concatenation in the supplied order.
    pub fn report(id: &str, mut reviews: Vec<Step>) -> Self {
        let requires: Vec<_> = reviews.iter().map(|s| s.id.clone()).collect();
        reviews.push(Step {
            id: id.into(),
            parts: requires.iter().cloned().map(Part::Use).collect(),
            requires,
            send_to: None,
        });
        Self { steps: reviews }
    }

    pub(super) fn order(&mut self) -> Result<()> {
        let mut remaining = BTreeMap::new();
        for step in &self.steps {
            let uses: BTreeSet<_> = step
                .parts
                .iter()
                .filter_map(|part| match part {
                    Part::Use(id) => Some(id),
                    Part::Text(_) => None,
                })
                .collect();
            if step.id.trim().is_empty()
                || step.parts.is_empty()
                || step.send_to.as_ref().is_some_and(|s| s.trim().is_empty())
                || uses != step.requires.iter().collect()
                || uses.len() != step.requires.len()
                || remaining.insert(&step.id, uses).is_some()
            {
                return Err("invalid task or dependencies");
            }
        }
        if remaining.is_empty() {
            return Err("empty goal");
        }
        let mut order = BTreeMap::new();
        while !remaining.is_empty() {
            let before = remaining.len();
            remaining.retain(|id, edges| {
                if edges.iter().all(|edge| order.contains_key(*edge)) {
                    order.insert((*id).clone(), order.len());
                    false
                } else {
                    true
                }
            });
            if remaining.len() == before {
                return Err("unknown or cyclic dependency");
            }
        }
        self.steps.sort_by_key(|step| order[&step.id]);
        Ok(())
    }
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Plan {
    location: [u64; 2],
    goal: Goal,
}

/// A local file assignment. No delivery authority is passed to a worker.
pub struct Task {
    pub id: String,
    pub inputs: BTreeMap<String, Vec<u8>>,
    /// A fresh path for this attempt, never the committed copy.
    pub output: PathBuf,
    pub cancel: Cancel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Done,
    Failed,
    Stopped,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Status {
    Blocked,
    Failed,
    Stopped,
    Invalid,
    Pending(Dispatch),
    Verified,
}

#[derive(Default)]
pub struct Progress {
    pub states: BTreeMap<String, Status>,
    paths: BTreeMap<String, PathBuf>,
}

impl Progress {
    pub fn complete(&self) -> bool {
        !self.states.is_empty() && self.states.values().all(|s| *s == Status::Verified)
    }

    /// Includes a checked file whose delivery is still pending.
    pub fn path(&self, id: &str) -> Option<&Path> {
        self.paths.get(id).map(PathBuf::as_path)
    }
}

struct Run<'a> {
    ledger: Ledger<'a>,
    log: Log,
    location: [u64; 2],
    progress: Progress,
    cancel: Cancel,
    running: JoinSet<(Step, TempDir, Outcome)>,
}

impl Records {
    /// Start or resume the same goal in a private host-owned directory. Workers
    /// may only prepare local files. The host separately authorizes deliveries.
    /// `lookup` must query the receiver, never issue or repeat an action.
    /// Signal `cancel` and await the result to drain running tasks.
    pub async fn orchestrate<F: Future<Output = Outcome> + Send + 'static>(
        &self,
        id: &str,
        directory: &Path,
        mut goal: Goal,
        cancel: Cancel,
        worker: impl FnMut(Task) -> F,
        lookup: impl FnMut(&Dispatch) -> Option<Receipt>,
    ) -> Result<Progress> {
        goal.order()?;
        let ledger = Ledger::start(self.seat.as_ref(), self.owner.clone(), id, directory).await?;
        // Do not let a second local resume start a worker during a long review.
        // The seat still fences each publication across crashes or stale writers.
        let key = digest(
            serde_json::json!([
                self.owner.product(),
                self.owner.person(),
                self.owner.agent(),
                id
            ])
            .to_string()
            .as_bytes(),
        );
        let lock = File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(ledger.directory.join(format!(".{key}.lock")))
            .map_err(|_| "cannot lock work")?;
        lock.try_lock().map_err(|_| "work already running")?;
        let mut log = ledger.read().await?;
        let location = ledger.location()?;
        let plan = Plan { location, goal };
        match &log.plan {
            Some(previous) if previous != &plan => return Err("work goal or directory changed"),
            Some(_) => {}
            None => log.plan = Some(ledger.write("plan", 1, &mut log, |_, _| Ok(plan)).await?),
        }
        let mut run = Run {
            ledger,
            log,
            location,
            progress: Progress::default(),
            cancel,
            running: JoinSet::new(),
        };
        if let Err(error) = run.drive(worker, lookup).await {
            run.cancel.cancel();
            while run.running.join_next().await.is_some() {}
            return Err(error);
        }
        Ok(run.progress)
    }
}

impl Log {
    // A receipt lookup or another worker can invalidate an earlier input
    // while its consumer is running. Check the entire dependency chain,
    // but hand the worker only the direct inputs authorized by this step.
    fn checked_inputs(
        &self,
        ledger: &Ledger<'_>,
        step: &Step,
    ) -> Result<BTreeMap<String, Vec<u8>>> {
        let mut inputs = BTreeMap::new();
        let direct: BTreeSet<_> = step.requires.iter().collect();
        let mut pending: Vec<_> = step.requires.iter().collect();
        let mut checked = BTreeSet::new();
        while let Some(id) = pending.pop() {
            if !checked.insert(id) {
                continue;
            }
            let output = self.outputs.get(id).ok_or("missing prerequisite")?;
            let bytes = output.read(ledger)?;
            if direct.contains(id) {
                inputs.insert(id.clone(), bytes);
            }
            pending.extend(output.used.keys());
        }
        Ok(inputs)
    }
}

impl Run<'_> {
    async fn drive<F: Future<Output = Outcome> + Send + 'static>(
        &mut self,
        mut worker: impl FnMut(Task) -> F,
        mut lookup: impl FnMut(&Dispatch) -> Option<Receipt>,
    ) -> Result<()> {
        let mut waiting =
            std::mem::take(&mut self.log.plan.as_mut().expect("saved plan").goal.steps);
        for step in &waiting {
            self.progress
                .states
                .insert(step.id.clone(), Status::Blocked);
        }
        loop {
            for step in std::mem::take(&mut waiting) {
                if self.cancel.is_cancelled() {
                    break;
                }
                if !step
                    .requires
                    .iter()
                    .all(|id| self.progress.states[id] == Status::Verified)
                {
                    waiting.push(step);
                    continue;
                }
                self.check_location()?;
                let inputs = self.log.checked_inputs(&self.ledger, &step)?;
                if let Some(saved) = self.log.outputs.get(&step.id) {
                    let (bytes, used) = self.compose(&step)?;
                    if saved.step != step
                        || saved.revision != 1
                        || saved.used != used
                        || saved.digest != digest(&bytes)
                    {
                        return Err("recorded artifact does not match the goal");
                    }
                    if saved.read(&self.ledger).is_ok() {
                        self.confirm(&step.id, &mut lookup)?;
                        continue;
                    }
                    // A delivery may already have happened. Require restoration
                    // of its original file instead of replaying its producer.
                    if step.send_to.is_some() {
                        self.progress.states.insert(step.id, Status::Invalid);
                        continue;
                    }
                }
                let stage = tempfile::tempdir_in(&self.ledger.directory)
                    .map_err(|_| "cannot stage task")?;
                let task = Task {
                    id: step.id.clone(),
                    inputs,
                    output: stage.path().join("output"),
                    cancel: self.cancel.clone(),
                };
                if self.cancel.is_cancelled() {
                    break;
                }
                let future = worker(task);
                self.running
                    .spawn(async move { (step, stage, future.await) });
            }
            let Some(joined) = self.running.join_next().await else {
                break;
            };
            let (step, stage, outcome) = joined.map_err(|_| "worker did not exit normally")?;
            let status = match outcome {
                Outcome::Failed => Status::Failed,
                Outcome::Stopped => Status::Stopped,
                Outcome::Done if self.cancel.is_cancelled() => Status::Stopped,
                Outcome::Done => {
                    if self.publish(&step, stage.path()).await? {
                        self.confirm(&step.id, &mut lookup)?;
                        continue;
                    }
                    Status::Invalid
                }
            };
            self.progress.states.insert(step.id, status);
        }
        self.check_location()?;
        for id in self.progress.paths.keys() {
            self.log.outputs[id].read(&self.ledger)?;
        }
        Ok(())
    }

    fn check_location(&self) -> Result<()> {
        if self.ledger.location()? != self.location {
            return Err("output directory changed");
        }
        Ok(())
    }

    fn compose(&self, step: &Step) -> Result<(Vec<u8>, BTreeMap<String, u64>)> {
        self.check_location()?;
        step.compose(&self.ledger, |id| {
            self.log.outputs.get(id).ok_or("missing input")
        })
    }

    /// Check the worker's file against the trusted recipe and fresh reads of
    /// the prerequisites. Publish an independent copy under the seat's fence.
    async fn publish(&mut self, step: &Step, stage: &Path) -> Result<bool> {
        let (expected, used) = self.compose(step)?;
        let path = stage.join("output");
        if !path
            .symlink_metadata()
            .is_ok_and(|m| m.is_file() && m.len() == expected.len() as u64)
            || !fs::read(path).is_ok_and(|bytes| bytes == expected)
        {
            return Ok(false);
        }
        let ledger = &self.ledger;
        let (kind, revision) = self.log.next();
        let output = ledger
            .write(kind, revision, &mut self.log, |fence, log| {
                // Acquiring the seat can suspend us after the worker has exited.
                if ledger.location()? != self.location {
                    return Err("output directory changed");
                }
                log.checked_inputs(ledger, step)?;
                let output = Output {
                    step: step.clone(),
                    revision: 1,
                    fence,
                    digest: digest(&expected),
                    used,
                };
                output.write(ledger, &expected)?;
                File::open(&ledger.directory)
                    .and_then(|d| d.sync_all())
                    .map_err(|_| "cannot save output directory")?;
                output.read(ledger)?;
                Ok(output)
            })
            .await?;
        self.log.outputs.insert(step.id.clone(), output);
        Ok(true)
    }

    fn confirm(
        &mut self,
        id: &str,
        lookup: &mut impl FnMut(&Dispatch) -> Option<Receipt>,
    ) -> Result<()> {
        let output = &self.log.outputs[id];
        let mut status = Status::Verified;
        if let Some(dispatch) = output.dispatch(&self.ledger)
            && !lookup(&dispatch).is_some_and(|receipt| receipt.confirms(&dispatch))
        {
            status = Status::Pending(dispatch);
        }
        self.check_location()?;
        output.read(&self.ledger)?;
        if self.cancel.is_cancelled() {
            status = Status::Stopped;
        }
        self.progress
            .paths
            .insert(id.into(), output.path(&self.ledger));
        self.progress.states.insert(id.into(), status);
        Ok(())
    }
}
