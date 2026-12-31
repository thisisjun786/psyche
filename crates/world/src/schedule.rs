// SPDX-License-Identifier: AGPL-3.0-only
//! World slots are supplied by the product. Nothing here reads the wall clock.
use psys_outlets::commit::{Commit, Record, Step, StepKey};
use psys_outlets::{At, Owner, outlets::SourceRef, run::WorkerError};
use serde::Serialize;
use std::collections::BTreeSet;

pub(crate) const DAY: u64 = 86_400_000;

/// Where somebody is. Who they are comes through `Voices`.
#[derive(Clone, Debug, Serialize)]
pub struct Participant {
    pub agent_id: String,
    pub place: String,
    pub free: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum How {
    Witnessed,
    Heard { from: String },
    Post { author: String, post: String },
}

#[derive(Clone, Debug)]
pub struct Observation {
    pub agent_id: String,
    pub occurred_at: At,
    pub learned_at: At,
    pub source: SourceRef,
    pub how: How,
    pub detail: String,
}

#[derive(Clone, Debug)]
pub struct Meeting {
    pub at: At,
    pub place: String,
    pub topic: String,
    pub participants: [Participant; 2],
    pub basis: Vec<SourceRef>,
}

#[derive(Clone, Debug)]
pub struct Day {
    /// Stable across restarts and unique per character in this world.
    pub name: String,
    pub agent: Participant,
    pub slots: Vec<At>,
    pub close: At,
    pub observations: Vec<Observation>,
    pub basis: Vec<SourceRef>,
}

#[derive(Clone, Debug)]
pub enum Activity {
    Meet(Meeting),
    Journal(Day),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    Open,
    Beat,
    Views,
    Entry,
    Summary,
}

#[derive(Debug)]
pub(crate) struct Slot {
    pub key: String,
    pub at: At,
    pub phase: Phase,
    pub activity: usize,
}

pub struct Schedule {
    pub(crate) owner: Owner,
    pub(crate) activities: Vec<Activity>,
    pub(crate) slots: Vec<Slot>,
}

pub(crate) fn valid_id(id: &str) -> bool {
    !id.trim().is_empty()
        && id.trim() == id
        && !id.contains(['/', '+'])
        && !id.chars().any(char::is_control)
}

impl Schedule {
    /// Supply the same plan after a restart. Append future work in World time order.
    /// Each pair and slot has one designated owner.
    pub fn new(owner: Owner, mut activities: Vec<Activity>) -> Result<Self, WorkerError> {
        if owner.agent() != "world" {
            return Err(WorkerError("expected world owner".into()));
        }
        let mut slots = Vec::new();
        for (activity, item) in activities.iter_mut().enumerate() {
            let mut add = |key, at, phase| {
                slots.push(Slot {
                    key,
                    at,
                    phase,
                    activity,
                })
            };
            match item {
                Activity::Meet(m) => {
                    m.participants.sort_by(|a, b| a.agent_id.cmp(&b.agent_id));
                    let [a, b] = m.ids();
                    if !valid_id(a)
                        || !valid_id(b)
                        || a == b
                        || m.place.trim().is_empty()
                        || m.topic.trim().is_empty()
                    {
                        return Err(WorkerError("invalid pair, place or topic".into()));
                    }
                    let id = format!("meet/{a}+{b}@{}", m.at.0);
                    for (suffix, phase) in [
                        ("open", Phase::Open),
                        ("1", Phase::Beat),
                        ("2", Phase::Beat),
                        ("close", Phase::Views),
                    ] {
                        add(format!("{id}/{suffix}"), m.at, phase);
                    }
                }
                Activity::Journal(d) => {
                    if !valid_id(&d.agent.agent_id) || !valid_id(&d.name) {
                        return Err(WorkerError("invalid day name or owner".into()));
                    }
                    if d.slots.iter().any(|at| *at >= d.close) {
                        return Err(WorkerError("day slot must precede close".into()));
                    }
                    d.observations
                        .retain(|o| o.agent_id == d.agent.agent_id && !o.detail.trim().is_empty());
                    d.observations.sort_by_key(|o| o.learned_at);
                    if d.observations.iter().any(|o| o.occurred_at > o.learned_at) {
                        return Err(WorkerError("observation predates event".into()));
                    }
                    let id = format!("day/{}/named/{}", d.agent.agent_id, d.name);
                    for &at in &d.slots {
                        add(format!("{id}/{}", at.0), at, Phase::Entry);
                    }
                    // The close key also detects repeated day names, even with disjoint slots.
                    add(format!("{id}/close"), d.close, Phase::Summary);
                }
            }
        }
        // Stable sorting keeps a meeting together and ahead of a simultaneous entry.
        slots.sort_by_cached_key(|s| {
            (
                s.at,
                matches!(s.phase, Phase::Entry | Phase::Summary),
                s.key.rsplit_once('/').map(|(id, _)| id.to_owned()),
            )
        });
        let mut keys = BTreeSet::new();
        if slots.iter().any(|s| !keys.insert(&s.key)) {
            return Err(WorkerError("duplicate world slot".into()));
        }
        Ok(Self {
            owner,
            activities,
            slots,
        })
    }
}

mod progress;
pub(crate) use progress::{Due, ended, scene};
impl Meeting {
    pub(crate) fn ids(&self) -> [&str; 2] {
        self.participants.each_ref().map(|p| p.agent_id.as_str())
    }
    pub(crate) fn possible(&self) -> bool {
        self.participants
            .iter()
            .all(|p| p.free && p.place == self.place)
    }
}
