// SPDX-License-Identifier: AGPL-3.0-only
//! The core's view of its workers and of the jobs it still has to place.
use super::{
    Admission, BestFit, Candidate, Missing, NodeCapabilities, NodePressure, Overload,
    PlacementPolicy, Requirements, Watermarks,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// What a worker says about itself, again and again.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeReport {
    pub capabilities: NodeCapabilities,
    pub pressure: NodePressure,
    /// The jobs it holds. Until a job appears here, the roster sets aside its
    /// slot and memory, so two quick placements cannot both count on them.
    #[serde(default)]
    pub jobs: BTreeSet<String>,
}

/// Why a worker that could run a job does not take it now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Unready {
    Overloaded(BTreeSet<Overload>),
    /// Free memory after what other jobs were promised.
    Memory {
        need: u64,
        free: u64,
    },
    /// It refused the job itself and has not reported since.
    Refused(BTreeSet<Overload>),
}

/// Why a job has no worker, for each worker by ID.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unplaced {
    /// Could run it, but not now.
    pub busy: BTreeMap<String, Unready>,
    /// Cannot run it at all.
    pub unfit: BTreeMap<String, Vec<Missing>>,
}

impl Unplaced {
    /// No worker in the roster can ever run this job. Tell the person what is
    /// missing. Waiting helps only if they attach another worker.
    #[must_use]
    pub fn impossible(&self) -> bool {
        self.busy.is_empty()
    }
}

impl fmt::Display for Unplaced {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.busy.is_empty() && self.unfit.is_empty() {
            return f.write_str("no worker is attached");
        }
        let reasons = |set: &BTreeSet<Overload>| {
            let all: Vec<_> = set.iter().map(ToString::to_string).collect();
            all.join(", ")
        };
        let mut lines = Vec::new();
        for (id, why) in &self.busy {
            lines.push(match why {
                Unready::Overloaded(set) | Unready::Refused(set) => {
                    format!("{id}: {}", reasons(set))
                }
                Unready::Memory { need, free } => {
                    format!("{id}: needs {need} bytes of free memory, has {free}")
                }
            });
        }
        for (id, missing) in &self.unfit {
            let all: Vec<_> = missing.iter().map(ToString::to_string).collect();
            lines.push(format!("{id}: {}", all.join(", ")));
        }
        f.write_str(&lines.join("; "))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Placed {
    /// Send it to this worker.
    On(String),
    /// It stays in the queue. [`Roster::start_waiting`] returns it once it fits.
    Waiting(Unplaced),
}

/// A job that left the queue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Started {
    pub job: String,
    pub node: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("no such worker")]
pub struct NoSuchNode;

struct Node {
    report: NodeReport,
    admission: Admission,
    refused: Option<BTreeSet<Overload>>,
}

struct Assigned {
    node: String,
    job: Requirements,
}

/// Every attached worker, where each job is and which jobs wait. A job stays
/// here until [`Roster::ended`].
pub struct Roster<P = BestFit> {
    policy: P,
    marks: Admission,
    nodes: BTreeMap<String, Node>,
    assigned: BTreeMap<String, Assigned>,
    waiting: Vec<(String, Requirements)>,
}

impl Default for Roster {
    fn default() -> Self {
        Self {
            policy: BestFit,
            marks: Admission::default(),
            nodes: BTreeMap::new(),
            assigned: BTreeMap::new(),
            waiting: Vec::new(),
        }
    }
}

impl<P: PlacementPolicy> Roster<P> {
    /// # Errors
    /// Fails if the watermarks are invalid.
    pub fn new(policy: P, marks: Watermarks) -> Result<Self, super::InvalidWatermarks> {
        Ok(Self {
            policy,
            marks: Admission::new(marks)?,
            nodes: BTreeMap::new(),
            assigned: BTreeMap::new(),
            waiting: Vec::new(),
        })
    }

    /// Attach a worker or take in its newest report. Call [`Self::start_waiting`] after.
    pub fn report(&mut self, id: &str, report: NodeReport) {
        let node = self.nodes.entry(id.into()).or_insert_with(|| Node {
            report: NodeReport::default(),
            admission: self.marks.clone(),
            refused: None,
        });
        node.admission.observe(&report.pressure);
        node.report = report;
        node.refused = None;
    }

    /// Detach a worker and list the jobs it holds. They stay assigned, because
    /// an unreachable worker may still be running them. Once the core knows
    /// that one ended or its lease ran out, call [`Self::requeue`] or
    /// [`Self::ended`].
    ///
    /// # Errors
    /// Fails if no such worker is attached.
    pub fn remove(&mut self, id: &str) -> Result<Vec<String>, NoSuchNode> {
        self.nodes.remove(id).ok_or(NoSuchNode)?;
        let held = self.assigned.iter().filter(|(_, a)| a.node == id);
        Ok(held.map(|(job, _)| job.clone()).collect())
    }

    /// Place a job, or keep it waiting and say why. A job the roster already
    /// has keeps its worker or its turn.
    pub fn offer(&mut self, job: &str, needs: Requirements) -> Placed {
        if let Some(assigned) = self.assigned.get(job) {
            return Placed::On(assigned.node.clone());
        }
        if let Some((_, needs)) = self.waiting.iter().find(|(id, _)| id == job) {
            // It can be ready by now. `start_waiting` starts it, so that order is kept.
            return Placed::Waiting(self.pick(needs).err().unwrap_or_default());
        }
        match self.pick(&needs) {
            Ok(node) => {
                self.assign(job.into(), node.clone(), needs);
                Placed::On(node)
            }
            Err(why) => {
                self.waiting.push((job.into(), needs));
                Placed::Waiting(why)
            }
        }
    }

    /// A worker turned a job down before it started. Another one gets it now,
    /// or it waits at the front of the queue. `None` means the worker does not
    /// hold that job, so nothing changed.
    pub fn refused(&mut self, job: &str, node: &str, why: BTreeSet<Overload>) -> Option<Placed> {
        if self.assigned.get(job)?.node != node {
            return None;
        }
        let needs = self.assigned.remove(job)?.job;
        if let Some(node) = self.nodes.get_mut(node) {
            node.refused = Some(why);
        }
        Some(self.again(job, needs))
    }

    /// Take a job back from its worker. Only call this once it can no longer
    /// run there, or its late result will be refused.
    pub fn requeue(&mut self, job: &str) -> Option<Placed> {
        let needs = self.assigned.remove(job)?.job;
        Some(self.again(job, needs))
    }

    fn again(&mut self, job: &str, needs: Requirements) -> Placed {
        match self.pick(&needs) {
            Ok(node) => {
                self.assign(job.into(), node.clone(), needs);
                Placed::On(node)
            }
            Err(why) => {
                self.waiting.insert(0, (job.into(), needs));
                Placed::Waiting(why)
            }
        }
    }

    /// Every waiting job that fits now, oldest first. A job that needs
    /// something rare does not hold up the ones behind it.
    pub fn start_waiting(&mut self) -> Vec<Started> {
        let mut started = Vec::new();
        for (job, needs) in std::mem::take(&mut self.waiting) {
            match self.pick(&needs) {
                Ok(node) => {
                    self.assign(job.clone(), node.clone(), needs);
                    started.push(Started { job, node });
                }
                Err(_) => self.waiting.push((job, needs)),
            }
        }
        started
    }

    /// The job is over or withdrawn. Returns whether the roster had it.
    pub fn ended(&mut self, job: &str) -> bool {
        let before = self.waiting.len();
        self.waiting.retain(|(id, _)| id != job);
        if let Some(assigned) = self.assigned.remove(job) {
            // The slot counts as free now, not at the next report.
            if let Some(node) = self.nodes.get_mut(&assigned.node)
                && node.report.jobs.remove(job)
            {
                let pressure = &mut node.report.pressure;
                pressure.active_slots = pressure.active_slots.saturating_sub(1);
                node.admission.observe(pressure);
            }
            return true;
        }
        self.waiting.len() < before
    }

    /// The worker that has this job.
    #[must_use]
    pub fn holder(&self, job: &str) -> Option<&str> {
        self.assigned.get(job).map(|a| a.node.as_str())
    }

    /// Every waiting job and why, in order.
    #[must_use]
    pub fn waiting(&self) -> Vec<(&str, Unplaced)> {
        self.waiting
            .iter()
            .map(|(job, needs)| (job.as_str(), self.pick(needs).err().unwrap_or_default()))
            .collect()
    }

    fn assign(&mut self, job: String, node: String, needs: Requirements) {
        self.assigned.insert(job, Assigned { node, job: needs });
    }

    fn pick(&self, job: &Requirements) -> Result<String, Unplaced> {
        let mut why = Unplaced::default();
        let mut ready = Vec::new();
        for (id, node) in &self.nodes {
            let missing = job.missing(id, &node.report.capabilities);
            if !missing.is_empty() {
                why.unfit.insert(id.clone(), missing);
                continue;
            }
            match self.room(id, node, job) {
                Ok(candidate) => ready.push(candidate),
                Err(unready) => {
                    why.busy.insert(id.clone(), unready);
                }
            }
        }
        if ready.is_empty() {
            return Err(why);
        }
        Ok(self.policy.choose(job, &ready).into())
    }

    fn room<'a>(
        &self,
        id: &'a str,
        node: &'a Node,
        job: &Requirements,
    ) -> Result<Candidate<'a>, Unready> {
        if let Some(why) = &node.refused {
            return Err(Unready::Refused(why.clone()));
        }
        node.admission.admit().map_err(Unready::Overloaded)?;
        let NodeReport {
            capabilities,
            pressure,
            jobs,
        } = &node.report;
        // Sent there, but not yet in its own count.
        let promised = self
            .assigned
            .iter()
            .filter(|(job, a)| a.node == id && !jobs.contains(*job));
        let (slots, memory) = promised.fold((0u32, 0u64), |(slots, memory), (_, a)| {
            (slots + 1, memory.saturating_add(a.job.memory))
        });
        let used_slots = pressure.active_slots.saturating_add(slots);
        if used_slots >= pressure.max_slots.min(capabilities.max_slots) {
            return Err(Unready::Overloaded([Overload::Slots].into()));
        }
        let free = pressure.memory_available.saturating_sub(memory);
        if job.memory > free {
            let need = job.memory;
            return Err(Unready::Memory { need, free });
        }
        Ok(Candidate {
            id,
            capabilities,
            used_slots,
            memory_available: free,
        })
    }
}
