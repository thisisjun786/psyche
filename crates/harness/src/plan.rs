// SPDX-License-Identifier: AGPL-3.0-only
//! The steps of one goal, fixed before the first one starts.
use crate::{Card, Criterion, Envelope, Proof, Reach, Step};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Plan {
    pub envelope: Envelope,
    #[serde(default)]
    pub cards: Vec<Card>,
    /// In any order.
    pub steps: Vec<Step>,
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum PlanError {
    #[error("the plan has no step")]
    Empty,
    #[error("a name is blank or used twice: {0:?}")]
    Name(String),
    #[error("{step} needs {needs}, which is not in the plan")]
    Unknown { step: String, needs: String },
    #[error("these steps wait for one another: {}", .0.join(", "))]
    Cycle(Vec<String>),
    #[error("{0} names no output and no criterion, so nothing could prove it")]
    NoEvidence(String),
    #[error("{0} acts outside and names no receipt")]
    NoReceipt(String),
    #[error("{0} acts outside, which this envelope does not reach")]
    Reach(String),
    #[error("no step works on these cards: {}", .0.join(", "))]
    Cards(Vec<String>),
    #[error("no step that has to run proves: {}", .0.join("; "))]
    Lines(Vec<String>),
}

impl Plan {
    /// Check the plan and return its steps in an order that can run.
    ///
    /// # Errors
    /// Names what is missing or contradicts itself.
    pub fn order(&self) -> Result<Vec<usize>, PlanError> {
        if self.steps.is_empty() {
            return Err(PlanError::Empty);
        }
        let mut ids = BTreeSet::new();
        for step in &self.steps {
            if step.id.trim().is_empty() || !ids.insert(step.id.as_str()) {
                return Err(PlanError::Name(step.id.clone()));
            }
            let mut slots = BTreeSet::new();
            for slot in &step.gives {
                if slot.name.trim().is_empty() || !slots.insert(&slot.name) {
                    return Err(PlanError::Name(slot.name.clone()));
                }
            }
            if step.gives.is_empty() && step.criteria.is_empty() {
                return Err(PlanError::NoEvidence(step.id.clone()));
            }
            if step.outward {
                if !step.criteria.iter().any(|c| c.proof == Proof::Receipt) {
                    return Err(PlanError::NoReceipt(step.id.clone()));
                }
                if self.envelope.reach != Reach::Act {
                    return Err(PlanError::Reach(step.id.clone()));
                }
            }
        }
        self.covered()?;
        for step in &self.steps {
            if let Some(needs) = step.needs.iter().find(|id| !ids.contains(id.as_str())) {
                return Err(PlanError::Unknown {
                    step: step.id.clone(),
                    needs: needs.clone(),
                });
            }
        }
        let mut order = Vec::new();
        let mut placed = BTreeSet::new();
        while order.len() < self.steps.len() {
            let before = order.len();
            for (at, step) in self.steps.iter().enumerate() {
                if !placed.contains(step.id.as_str())
                    && step.needs.iter().all(|id| placed.contains(id.as_str()))
                {
                    placed.insert(step.id.as_str());
                    order.push(at);
                }
            }
            if order.len() == before {
                let left = ids.difference(&placed).map(|id| (*id).into()).collect();
                return Err(PlanError::Cycle(left));
            }
        }
        Ok(order)
    }

    /// Every card has a step, and every line of a card and of the goal has a
    /// step that owes its proof and cannot be left out.
    fn covered(&self) -> Result<(), PlanError> {
        let mut by_card: BTreeMap<&str, BTreeSet<&Criterion>> = BTreeMap::new();
        for step in &self.steps {
            if let Some(card) = &step.card {
                let owed = by_card.entry(card).or_default();
                if !step.optional {
                    owed.extend(&step.criteria);
                }
            }
        }
        let missing: Vec<_> = self
            .cards
            .iter()
            .filter(|card| !by_card.contains_key(card.id.as_str()))
            .map(|card| card.id.clone())
            .collect();
        if !missing.is_empty() {
            return Err(PlanError::Cards(missing));
        }
        let of_cards = self.cards.iter().flat_map(|card| {
            let owed = &by_card[card.id.as_str()];
            card.done_when
                .iter()
                .filter(|line| !owed.contains(&Criterion::read(line)))
                .map(|line| format!("{}: {line}", card.id))
        });
        let of_goal = self
            .envelope
            .criteria
            .iter()
            .filter(|c| {
                let owes = |step: &Step| !step.optional && step.criteria.contains(c);
                !self.steps.iter().any(owes)
            })
            .map(|c| c.text.clone());
        let lines: Vec<_> = of_cards.chain(of_goal).collect();
        if lines.is_empty() {
            Ok(())
        } else {
            Err(PlanError::Lines(lines))
        }
    }
}
