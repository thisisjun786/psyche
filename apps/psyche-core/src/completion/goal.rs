// SPDX-License-Identifier: AGPL-3.0-only
//! Work split into steps, for [advice](super::advice) on who does each.
use super::{Part, Result, Step};
use psys_types::Cancel;
use std::collections::{BTreeMap, BTreeSet};

/// A host-authorized goal. Declaration order is independent of execution order.
#[derive(Clone)]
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

/// One step at the moment it is handed to a worker.
pub struct Task {
    pub id: String,
    pub inputs: BTreeMap<String, Vec<u8>>,
    pub cancel: Cancel,
}
