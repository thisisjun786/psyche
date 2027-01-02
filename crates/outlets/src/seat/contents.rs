// SPDX-License-Identifier: AGPL-3.0-only
//! A whole seat as values, so that one kind of seat can take over from another.
//! Every number stays as it was: records name each other by them, and so do the
//! conversations.
use crate::{
    Owner,
    commit::{Record, Step, StepKey},
};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Contents {
    pub engines: BTreeMap<String, Engine>,
    /// The steps in a row that an engine gave up on, for one owner.
    pub streaks: BTreeMap<(String, Owner), Vec<String>>,
    pub sources: BTreeMap<String, Source>,
    /// The last number that a claim got.
    pub fence: u64,
    /// The last number that a record or an empty step got.
    pub last: u64,
    pub attempts: Vec<Attempt>,
    /// In the order of their numbers, as `records`.
    pub completions: Vec<Completion>,
    /// A withdrawn one has an empty body.
    pub records: Vec<Record>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Engine {
    pub generation: u64,
    pub running: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Source {
    pub revision: u64,
    /// Its place among the withdrawals, which count from one.
    pub fallen: Option<u64>,
}

/// A step that was claimed and has no result yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attempt {
    pub step: Step,
    pub generation: u64,
    pub fence: u64,
    pub until: u64,
    pub hold_ms: u64,
    pub tries: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Completion {
    pub engine: String,
    pub owner: Owner,
    pub key: StepKey,
    pub last: u64,
    pub records: Vec<u64>,
}

impl Contents {
    /// Put the lists in one order, so that equal seats compare equal.
    pub fn sort(&mut self) {
        self.attempts.sort_by(|a, b| {
            let name = |a: &Attempt| (a.step.engine.clone(), a.step.owner.clone());
            name(a)
                .cmp(&name(b))
                .then_with(|| a.step.key.cmp(&b.step.key))
        });
        self.completions.sort_by_key(|done| done.last);
        self.records.sort_by_key(|record| record.seq);
    }

    /// The first reason why no seat can have held this.
    #[must_use]
    pub fn flaw(&self) -> Option<&'static str> {
        let numbers: BTreeSet<_> = self.records.iter().map(|record| record.seq).collect();
        let falls: BTreeSet<_> = self.sources.values().filter_map(|s| s.fallen).collect();
        let fallen = self.sources.values().filter(|s| s.fallen.is_some()).count();
        let named = |n: &u64| self.sources.contains_key(&format!("record:{n}"));
        if numbers.len() != self.records.len() || !numbers.iter().all(named) {
            return Some("a record has no number of its own");
        }
        if !self
            .completions
            .iter()
            .flat_map(|c| &c.records)
            .all(|n| numbers.contains(n))
        {
            return Some("a finished step names a record that is missing");
        }
        let after = self.completions.iter().map(|c| c.last).chain(numbers);
        if after.max().is_some_and(|n| n > self.last) {
            return Some("a record comes after the last number");
        }
        if falls.len() != fallen || !falls.iter().copied().eq(1..=fallen as u64) {
            return Some("the withdrawals have no clear order");
        }
        None
    }
}
