// SPDX-License-Identifier: AGPL-3.0-only
//! Which worker a job runs on, and when a worker takes no more.
//!
//! A worker reports a [`NodeReport`]. The core keeps them in a [`Roster`] and
//! offers it every job. The roster never picks a worker that lacks something
//! the job needs, says what is missing, and keeps a job that has to wait. It
//! starts nothing and grants nothing. Which job is worth doing, and by which
//! agent, stays with the product.
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fmt;

mod pressure;
mod roster;

pub use pressure::{Admission, InvalidWatermarks, NodePressure, Overload, Watermark, Watermarks};
pub use roster::{NoSuchNode, NodeReport, Placed, Roster, Started, Unplaced, Unready};

/// What a worker is. Sizes are in bytes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeCapabilities {
    /// As `std::env::consts::OS` names it, such as `linux` or `macos`.
    pub os: String,
    /// As `std::env::consts::ARCH` names it, such as `x86_64` or `aarch64`.
    pub arch: String,
    pub cpu_cores: u32,
    pub memory_total: u64,
    #[serde(default)]
    pub gpus: Vec<Gpu>,
    /// How many jobs its owner lets it run at once.
    pub max_slots: u32,
    /// Whatever else its owner says about it, such as `xcode` or `office-lan`.
    #[serde(default)]
    pub tags: BTreeSet<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Gpu {
    pub name: String,
    /// Memory for the GPU. A GPU that shares the main memory reports all of it.
    pub memory: u64,
    /// Interfaces it offers, such as `cuda` or `metal`.
    #[serde(default)]
    pub labels: BTreeSet<String>,
}

/// What a job needs. The default runs anywhere.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Requirements {
    pub os: Option<String>,
    pub arch: Option<String>,
    pub cpu_cores: u32,
    /// Free memory it needs when it starts.
    pub memory: u64,
    pub gpu: Option<GpuNeed>,
    pub tags: BTreeSet<String>,
    pub affinity: Option<Affinity>,
}

/// One GPU that has all of this.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GpuNeed {
    pub memory: u64,
    pub labels: BTreeSet<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Affinity {
    /// Better there, for example because the files are already on it.
    Prefer(String),
    /// Only there.
    Only(String),
}

/// Something a worker lacks for good. Waiting does not help.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Missing {
    Node { need: String },
    Os { need: String, has: String },
    Arch { need: String, has: String },
    CpuCores { need: u32, has: u32 },
    Memory { need: u64, has: u64 },
    Gpu { need: GpuNeed },
    Tags { need: BTreeSet<String> },
}

impl fmt::Display for Missing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let list = |set: &BTreeSet<String>| set.iter().cloned().collect::<Vec<_>>().join(", ");
        match self {
            Self::Node { need } => write!(f, "the job runs only on {need}"),
            Self::Os { need, has } => write!(f, "needs {need}, has {has}"),
            Self::Arch { need, has } => write!(f, "needs {need}, has {has}"),
            Self::CpuCores { need, has } => write!(f, "needs {need} CPU cores, has {has}"),
            Self::Memory { need, has } => write!(f, "needs {need} bytes of memory, has {has}"),
            Self::Gpu { need } if need.labels.is_empty() => {
                write!(f, "needs a GPU with {} bytes of memory", need.memory)
            }
            Self::Gpu { need } => write!(
                f,
                "needs a GPU with {} bytes of memory and {}",
                need.memory,
                list(&need.labels)
            ),
            Self::Tags { need } => write!(f, "lacks {}", list(need)),
        }
    }
}

impl Requirements {
    /// Everything `node` lacks for this job. Empty means that it can run there.
    #[must_use]
    pub fn missing(&self, id: &str, node: &NodeCapabilities) -> Vec<Missing> {
        let mut missing = Vec::new();
        if let Some(Affinity::Only(need)) = &self.affinity
            && need != id
        {
            missing.push(Missing::Node { need: need.clone() });
        }
        if let Some(need) = self.os.as_ref().filter(|os| **os != node.os) {
            let (need, has) = (need.clone(), node.os.clone());
            missing.push(Missing::Os { need, has });
        }
        if let Some(need) = self.arch.as_ref().filter(|arch| **arch != node.arch) {
            let (need, has) = (need.clone(), node.arch.clone());
            missing.push(Missing::Arch { need, has });
        }
        if self.cpu_cores > node.cpu_cores {
            let (need, has) = (self.cpu_cores, node.cpu_cores);
            missing.push(Missing::CpuCores { need, has });
        }
        if self.memory > node.memory_total {
            let (need, has) = (self.memory, node.memory_total);
            missing.push(Missing::Memory { need, has });
        }
        if let Some(need) = &self.gpu
            && !node
                .gpus
                .iter()
                .any(|gpu| gpu.memory >= need.memory && gpu.labels.is_superset(&need.labels))
        {
            missing.push(Missing::Gpu { need: need.clone() });
        }
        let need: BTreeSet<_> = self.tags.difference(&node.tags).cloned().collect();
        if !need.is_empty() {
            missing.push(Missing::Tags { need });
        }
        missing
    }

    fn prefers(&self, id: &str) -> bool {
        matches!(&self.affinity, Some(Affinity::Prefer(node) | Affinity::Only(node)) if node == id)
    }
}

/// A worker that has everything a job needs and room for it now.
#[derive(Clone, Copy, Debug)]
pub struct Candidate<'a> {
    pub id: &'a str,
    pub capabilities: &'a NodeCapabilities,
    pub used_slots: u32,
    pub memory_available: u64,
}

/// Chooses among workers that can all run the job.
pub trait PlacementPolicy {
    /// The ID of one of `ready`, which is sorted by ID and never empty. The
    /// same input has to give the same answer.
    fn choose<'a>(&self, job: &Requirements, ready: &[Candidate<'a>]) -> &'a str;
}

/// Takes the preferred worker, then one whose GPU would not sit idle, then the
/// one with the smallest share of its slots in use, then the most free memory,
/// then the first ID.
#[derive(Clone, Copy, Debug, Default)]
pub struct BestFit;

impl PlacementPolicy for BestFit {
    fn choose<'a>(&self, job: &Requirements, ready: &[Candidate<'a>]) -> &'a str {
        let rank = |node: &Candidate<'_>| {
            let slots = u64::from(node.capabilities.max_slots.max(1));
            (
                !job.prefers(node.id),
                job.gpu.is_none() && !node.capabilities.gpus.is_empty(),
                (u64::from(node.used_slots) << 32) / slots,
                std::cmp::Reverse(node.memory_available),
            )
        };
        // `min_by_key` keeps the first of equals, and the slice is in ID order.
        ready
            .iter()
            .min_by_key(|node| rank(node))
            .map_or("", |node| node.id)
    }
}
