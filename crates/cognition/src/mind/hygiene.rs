// SPDX-License-Identifier: AGPL-3.0-only
//! Source content is immutable. Only the host may register a decision or
//! report a delivery or use. A judgment result can supply a candidate.
use super::{
    claim::{Moment, Ref},
    decision::{Decision, Event},
    recall::{RankAudit, Usage},
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Retention {
    Standard,
    Pinned,
    Permanent,
    Until(Moment),
}

impl Retention {
    pub fn permits(self, now: Moment) -> bool {
        !matches!(self, Self::Until(end) if now >= end)
    }

    fn exempt(self) -> bool {
        matches!(self, Self::Pinned | Self::Permanent)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Opening {
    None,
    Candidate,
    Unresolved,
}

/// One original or derivative, keyed by its exact source revision in the
/// commit seat. A derivative uses its own record ID with made_from edges.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Memory {
    pub source: Ref,
    pub text: String,
    pub created_at: Moment,
    /// First idle sweep allowed to remove it from the working set.
    pub prune_at: Moment,
    pub private: bool,
    pub retention: Retention,
    pub opening: Opening,
}

/// Why the latest recall that considered this memory gave it or left it out.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct LastRank {
    pub at: Moment,
    pub audit: RankAudit,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Stored {
    pub memory: Memory,
    pub decision: Option<Decision>,
    pub usage: Usage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ranked: Option<LastRank>,
    /// IDs of the latest events, as they were applied. Exposures are frequent
    /// and must not push out the ones that count.
    events: Vec<String>,
    exposures: Vec<String>,
    #[serde(default)]
    event_times: Times,
    #[serde(default)]
    exposure_times: Times,
}

/// When the events of one list happened, in the same order.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Times {
    kept: Vec<Moment>,
    /// The latest that the list has forgotten.
    forgotten: Option<Moment>,
}

/// How many event IDs a record remembers to recognize a retry.
pub const EVENTS_KEPT: usize = 64;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Signal {
    Exposed,
    ConfirmedUse,
    HandoffAttached,
    Decision(Event),
}

impl Stored {
    pub fn new(memory: Memory) -> Self {
        let decision = match memory.opening {
            Opening::None => None,
            Opening::Candidate => Some(Decision::candidate(memory.created_at)),
            Opening::Unresolved => Some(Decision::unresolved(memory.created_at)),
        };
        Self {
            memory,
            decision,
            usage: Usage::default(),
            ranked: None,
            events: Vec::new(),
            exposures: Vec::new(),
            event_times: Times::default(),
            exposure_times: Times::default(),
        }
    }

    /// Whether an idle sweep may take it out of the working set. A confirmed
    /// use or handoff keeps it for as long again as a new memory gets.
    pub fn prunable(&self, now: Moment) -> bool {
        !self.memory.retention.permits(now) || now >= self.window_end()
    }

    /// When the working set stops needing it, if nothing changes until then.
    pub fn prunable_at(&self) -> Moment {
        match self.memory.retention {
            Retention::Until(end) => end.min(self.window_end()),
            _ => self.window_end(),
        }
    }

    fn window_end(&self) -> Moment {
        let m = &self.memory;
        let window = m.prune_at.0.saturating_sub(m.created_at.0);
        let after = |used: Moment| Moment(used.0.saturating_add(window));
        let kept = self.usage.last_used_at.map(after);
        kept.map_or(m.prune_at, |end| end.max(m.prune_at))
    }

    /// Keep the newest ranking only. False if this one is not newer.
    #[must_use]
    pub fn rank(&mut self, rank: LastRank) -> bool {
        let newer = self.ranked.is_none_or(|old| old.at < rank.at);
        if newer {
            self.ranked = Some(rank);
        }
        newer
    }

    /// Only eligible rows should be offered to Pieria. A prune deadline
    /// changes working membership, never the review schedule.
    pub fn due(&self, now: Moment) -> Option<Moment> {
        let d = self.decision.as_ref()?;
        let policy = self.memory.retention;
        (policy.permits(now) && d.eligible(now, policy.exempt())).then(|| d.review_due_at())
    }

    pub fn doctor(&self, now: Moment) -> bool {
        let policy = self.memory.retention;
        policy.permits(now)
            && self
                .decision
                .as_ref()
                .is_some_and(|d| d.doctor(now, policy.exempt()))
    }

    /// Apply one event under the host's stable ID for it. A blank ID, or one
    /// of the last [`EVENTS_KEPT`] applied to this record, changes nothing.
    /// An unknown one no newer than those already forgotten may be one of them,
    /// so it changes nothing either. Two hosts can therefore report the same
    /// backlog. Exposures are counted separately.
    #[must_use]
    pub fn apply(&mut self, event: &str, signal: Signal, now: Moment) -> bool {
        let (ids, times) = match signal {
            Signal::Exposed => (&self.exposures, &self.exposure_times),
            _ => (&self.events, &self.event_times),
        };
        let maybe = times.forgotten.is_some_and(|last| now <= last);
        let seen = maybe || ids.iter().any(|e| e == event);
        if event.trim().is_empty() || seen {
            return false;
        }
        let changed = self.change(signal, now);
        if changed {
            let (ids, times) = match signal {
                Signal::Exposed => (&mut self.exposures, &mut self.exposure_times),
                _ => (&mut self.events, &mut self.event_times),
            };
            ids.push(event.into());
            times.kept.push(now);
            if ids.len() > EVENTS_KEPT {
                // The oldest one, which need not be the first to arrive. Those
                // from before times were kept come first and have none.
                let bare = ids.len() - times.kept.len();
                let oldest = (0..times.kept.len()).min_by_key(|n| times.kept[*n]);
                let n = oldest.filter(|_| bare == 0);
                ids.remove(n.unwrap_or(0));
                times.forgotten = times.forgotten.max(n.map(|n| times.kept.remove(n)));
            }
        }
        changed
    }

    fn change(&mut self, signal: Signal, now: Moment) -> bool {
        let policy = self.memory.retention;
        if !policy.permits(now) || now < self.memory.created_at {
            return false;
        }
        let u = &mut self.usage;
        let count = match signal {
            Signal::Decision(event) => {
                return self
                    .decision
                    .as_mut()
                    .is_some_and(|d| d.apply(event, now, policy.exempt()));
            }
            Signal::Exposed => &mut u.exposures,
            Signal::ConfirmedUse => &mut u.confirmed,
            Signal::HandoffAttached => &mut u.handoffs,
        };
        *count = count.saturating_add(1);
        if signal != Signal::Exposed {
            u.last_used_at = Some(u.last_used_at.map_or(now, |t| t.max(now)));
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_use_keeps_a_memory_in_the_working_set_past_its_window() {
        let mut row = Stored::new(Memory {
            source: Ref {
                id: "a".into(),
                revision: 1,
            },
            text: "a".into(),
            created_at: Moment(100),
            prune_at: Moment(130),
            private: false,
            retention: Retention::Standard,
            opening: Opening::None,
        });
        assert!(!row.prunable(Moment(129)));
        assert_eq!(row.prunable_at(), Moment(130));
        assert!(row.prunable(Moment(130)));
        assert!(row.apply("shown", Signal::Exposed, Moment(128)));
        assert!(row.prunable(Moment(130)));
        assert!(row.apply("used", Signal::ConfirmedUse, Moment(120)));
        assert!(!row.prunable(Moment(149)));
        assert!(row.prunable(Moment(150)));
        assert_eq!(row.prunable_at(), Moment(150));
        // A lapsed retention outweighs any use.
        row.memory.retention = Retention::Until(Moment(125));
        assert!(row.prunable(Moment(125)));
        assert_eq!(row.prunable_at(), Moment(125));
        row.memory.retention = Retention::Permanent;
        row.memory.prune_at = Moment(i64::MAX);
        assert!(!row.prunable(Moment(i64::MAX - 1)));
    }

    #[test]
    fn exposures_do_not_push_a_confirmed_use_out_of_the_retry_window() {
        let source = Ref {
            id: "a".into(),
            revision: 1,
        };
        let mut row = Stored::new(Memory {
            source,
            text: "a".into(),
            created_at: Moment(0),
            prune_at: Moment(0),
            private: false,
            retention: Retention::Standard,
            opening: Opening::None,
        });
        assert!(row.apply("use", Signal::ConfirmedUse, Moment(1)));
        for n in 0..=EVENTS_KEPT {
            let id = n.to_string();
            assert!(row.apply(&id, Signal::Exposed, Moment(1)));
            assert!(!row.apply(&id, Signal::Exposed, Moment(1)));
        }
        assert!(!row.apply("use", Signal::ConfirmedUse, Moment(2)));
        assert!(!row.apply(" ", Signal::ConfirmedUse, Moment(2)));
        assert_eq!(row.usage.confirmed, 1);
        for n in 1..EVENTS_KEPT {
            assert!(row.apply(&n.to_string(), Signal::HandoffAttached, Moment(3)));
            assert!(!row.apply("use", Signal::ConfirmedUse, Moment(3)));
        }
        assert_eq!(row.events.len(), EVENTS_KEPT);
        assert_eq!(row.exposures.len(), EVENTS_KEPT);
    }

    #[test]
    fn a_backlog_that_two_hosts_report_counts_once() {
        let mut row = Stored::new(Memory {
            source: Ref {
                id: "a".into(),
                revision: 1,
            },
            text: "a".into(),
            created_at: Moment(0),
            prune_at: Moment(1_000),
            private: false,
            retention: Retention::Standard,
            opening: Opening::None,
        });
        const RUNS: i64 = 3 * EVENTS_KEPT as i64;
        for _ in 0..2 {
            for n in 1..=RUNS {
                let _ = row.apply(&format!("{n}#shown"), Signal::Exposed, Moment(n));
                let _ = row.apply(&format!("{n}#used"), Signal::ConfirmedUse, Moment(n));
            }
        }
        let count = RUNS as u64;
        assert_eq!((row.usage.exposures, row.usage.confirmed), (count, count));
        // A late event that was applied early does not hide the others.
        let mut late = Stored::new(row.memory.clone());
        assert!(late.apply("late", Signal::HandoffAttached, Moment(RUNS + 1)));
        for n in 1..=RUNS {
            assert!(late.apply(&n.to_string(), Signal::ConfirmedUse, Moment(n)));
        }
        assert!(!late.apply("late", Signal::HandoffAttached, Moment(RUNS + 1)));
        // It survives storage, and what comes next still counts.
        let text = serde_json::to_string(&row).unwrap();
        let mut row: Stored = serde_json::from_str(&text).unwrap();
        assert!(!row.apply("1#used", Signal::ConfirmedUse, Moment(1)));
        assert!(row.apply("next", Signal::ConfirmedUse, Moment(RUNS + 1)));
        // A record from before the times were kept opens too.
        let mut old = serde_json::to_value(&row).unwrap();
        let fields = old.as_object_mut().unwrap();
        fields.retain(|name, _| !name.ends_with("_times"));
        let mut old: Stored = serde_json::from_value(old).unwrap();
        assert!(!old.apply("next", Signal::ConfirmedUse, Moment(RUNS + 1)));
        assert!(old.apply("later", Signal::ConfirmedUse, Moment(RUNS + 2)));
    }
}
