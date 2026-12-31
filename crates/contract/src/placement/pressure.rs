// SPDX-License-Identifier: AGPL-3.0-only
//! How busy a worker is, and when that means no new work.
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fmt;

/// How busy a worker is right now. Sizes are in bytes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodePressure {
    /// Runnable work as a percentage of the CPU cores. A queue goes above 100.
    pub cpu_percent: u32,
    pub memory_total: u64,
    pub memory_available: u64,
    /// The disk that holds the slots.
    pub disk_total: u64,
    pub disk_available: u64,
    pub active_slots: u32,
    pub max_slots: u32,
    /// Its owner wants it to finish what it has and take nothing new.
    #[serde(default)]
    pub draining: bool,
}

/// Work stops coming in at `stop` and comes in again at `resume`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Watermark {
    pub stop: u32,
    pub resume: u32,
}

/// All in percent. An ordinary build uses every core, so the CPU limit is well
/// above 100.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Watermarks {
    /// Stops at or above `stop` and resumes at or below `resume`.
    pub cpu: Watermark,
    /// Free memory. Stops at or below `stop` and resumes at or above `resume`.
    pub free_memory: Watermark,
    /// Free disk, like `free_memory`.
    pub free_disk: Watermark,
}

impl Default for Watermarks {
    fn default() -> Self {
        let mark = |stop, resume| Watermark { stop, resume };
        Self {
            cpu: mark(250, 150),
            free_memory: mark(8, 16),
            free_disk: mark(5, 10),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the {0} watermarks leave no gap between stopping and resuming")]
pub struct InvalidWatermarks(pub &'static str);

/// Why a worker takes nothing new at the moment.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Overload {
    Draining,
    Slots,
    Cpu,
    Memory,
    Disk,
}

impl fmt::Display for Overload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Draining => "finishing its work",
            Self::Slots => "no free slot",
            Self::Cpu => "CPU busy",
            Self::Memory => "low memory",
            Self::Disk => "low disk space",
        })
    }
}

/// Decides whether a worker takes new work. The worker and the core can each
/// keep one. It never touches work that has already started.
///
/// CPU, memory and disk need to recover past `resume` before work comes in
/// again, so a value that hovers around one limit cannot switch the worker on
/// and off. A free slot can be used at once.
#[derive(Clone, Debug, Default)]
pub struct Admission {
    marks: Watermarks,
    held: BTreeSet<Overload>,
}

impl Admission {
    /// # Errors
    /// Fails if a resource would resume on the wrong side of where it stops.
    pub fn new(marks: Watermarks) -> Result<Self, InvalidWatermarks> {
        if marks.cpu.resume >= marks.cpu.stop {
            return Err(InvalidWatermarks("CPU"));
        }
        for (name, mark) in [
            ("free memory", marks.free_memory),
            ("free disk", marks.free_disk),
        ] {
            if mark.resume <= mark.stop || mark.resume > 100 {
                return Err(InvalidWatermarks(name));
            }
        }
        Ok(Self {
            marks,
            held: BTreeSet::new(),
        })
    }

    /// Take in a new reading.
    pub fn observe(&mut self, now: &NodePressure) {
        let cpu = self.marks.cpu;
        self.latch(
            Overload::Cpu,
            now.cpu_percent >= cpu.stop,
            now.cpu_percent <= cpu.resume,
        );
        for (what, mark, free, total) in [
            (
                Overload::Memory,
                self.marks.free_memory,
                now.memory_available,
                now.memory_total,
            ),
            (
                Overload::Disk,
                self.marks.free_disk,
                now.disk_available,
                now.disk_total,
            ),
        ] {
            let scaled = u128::from(free) * 100;
            let at = |percent: u32| u128::from(total) * u128::from(percent);
            self.latch(what, scaled <= at(mark.stop), scaled >= at(mark.resume));
        }
        self.latch(Overload::Draining, now.draining, !now.draining);
        let full = now.active_slots >= now.max_slots;
        self.latch(Overload::Slots, full, !full);
    }

    fn latch(&mut self, what: Overload, stop: bool, resume: bool) {
        if stop {
            self.held.insert(what);
        } else if resume {
            self.held.remove(&what);
        }
    }

    /// Whether one more job may start.
    ///
    /// # Errors
    /// Names every reason against it. The job then belongs to another worker
    /// or a queue.
    pub fn admit(&self) -> Result<(), BTreeSet<Overload>> {
        if self.held.is_empty() {
            Ok(())
        } else {
            Err(self.held.clone())
        }
    }
}
