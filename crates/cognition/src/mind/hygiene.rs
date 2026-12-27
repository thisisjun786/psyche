// SPDX-License-Identifier: MIT
//! Source content is immutable. Only the host may register a decision or
//! report a delivery or use. A judgment result can supply a candidate.
use super::{
    claim::{Moment, Ref},
    decision::{Decision, Event},
    recall::Usage,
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

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Stored {
    pub memory: Memory,
    pub decision: Option<Decision>,
    pub usage: Usage,
    /// IDs of the latest applied events, oldest first. Exposures are frequent
    /// and must not push out the ones that count.
    events: Vec<String>,
    exposures: Vec<String>,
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
            events: Vec::new(),
            exposures: Vec::new(),
        }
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
    /// Exposures are counted separately.
    #[must_use]
    pub fn apply(&mut self, event: &str, signal: Signal, now: Moment) -> bool {
        let seen = |s: &Self| match signal {
            Signal::Exposed => s.exposures.iter().any(|e| e == event),
            _ => s.events.iter().any(|e| e == event),
        };
        if event.trim().is_empty() || seen(self) {
            return false;
        }
        let changed = self.change(signal, now);
        if changed {
            let ids = match signal {
                Signal::Exposed => &mut self.exposures,
                _ => &mut self.events,
            };
            if ids.len() == EVENTS_KEPT {
                ids.remove(0);
            }
            ids.push(event.into());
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
}
