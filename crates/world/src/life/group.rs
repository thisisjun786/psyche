// SPDX-License-Identifier: MIT
//! One round of a group conversation. The host supplies the scene and the draws,
//! and decides how to take each turn. Scheduling writes no records.

use super::ledger::Setting;
use std::collections::BTreeSet;

mod mentions;
#[cfg(test)]
mod tests;

/// One seat in the scene, in the order supplied by the host.
#[derive(Clone, Copy, Debug)]
pub struct Speaker<'a> {
    pub agent: &'a str,
    pub active: bool,
    /// A speaker needs a probability in (0, 1] even when addressed by name.
    pub probability: f64,
}

#[derive(Clone, Copy, Debug)]
pub enum Order<'a> {
    /// Each eligible speaker once in roster order, including the last speaker.
    Fixed,
    /// Unambiguous full names in mention order, then a draw among the rest.
    /// The previous speaker can return only when no other speaker is eligible.
    Free {
        text: &'a str,
        previous: Option<&'a str>,
    },
}

/// Agent IDs in the order to call. The first is the next speaker.
#[derive(Debug)]
pub struct GroupTurns<'a>(Vec<&'a str>);

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    NoSpeakers,
    Complete,
}

#[derive(Debug)]
pub struct TurnFailure<'a, E> {
    pub completed: &'a [&'a str],
    pub failed: &'a str,
    pub remaining: &'a [&'a str],
    pub error: E,
}

impl Setting {
    /// Plan a round against the cast. Unknown IDs are ignored. The first seat
    /// for an ID determines its availability and chance throughout the round.
    /// Supply uniform u32 draws, replaying the same stream to repeat a plan.
    pub fn group_turns(
        &self,
        group: &[Speaker<'_>],
        order: Order<'_>,
        mut draw: impl FnMut() -> u32,
    ) -> GroupTurns<'_> {
        let mut seen = BTreeSet::new();
        let mut people = Vec::new();
        let mut pool = Vec::new();
        for seat in group {
            if !seen.insert(seat.agent) {
                continue;
            }
            let Some(person) = self.person(seat.agent) else {
                continue;
            };
            // A name belonging to an unavailable person must not be
            // reinterpreted as a shorter name belonging to someone else.
            people.push(person);
            if seat.active && seat.probability > 0.0 && seat.probability <= 1.0 {
                pool.push((person.id.as_str(), seat.probability));
            }
        }
        let (text, previous) = match order {
            Order::Free { text, previous } if pool.len() > 1 => (text, previous),
            _ => return GroupTurns(pool.into_iter().map(|(id, _)| id).collect()),
        };
        pool.retain(|&(id, _)| Some(id) != previous);
        let mut selected = Vec::new();
        for id in mentions::resolve(text, &people) {
            if let Some(i) = pool.iter().position(|&(agent, _)| agent == id) {
                selected.push(pool.remove(i).0);
            }
        }

        // Shuffle once. The first in the shuffle is also a random fallback
        // if every probability draw misses, without any retry loop.
        for n in (2..=pool.len()).rev() {
            let index = ((u128::from(draw()) * n as u128) >> 32) as usize;
            pool.swap(n - 1, index);
        }
        for &(id, probability) in &pool {
            if f64::from(draw()) < probability * (f64::from(u32::MAX) + 1.0) {
                selected.push(id);
            }
        }
        if selected.is_empty()
            && let Some(&(id, _)) = pool.first()
        {
            selected.push(id);
        }
        GroupTurns(selected)
    }
}

impl<'a> GroupTurns<'a> {
    pub fn speakers(&self) -> &[&'a str] {
        &self.0
    }

    /// Stop at the first error and report which calls already completed.
    /// A plan with no eligible speakers makes no calls.
    pub fn run<E>(
        &self,
        mut call: impl FnMut(&'a str) -> Result<(), E>,
    ) -> Result<Outcome, TurnFailure<'_, E>> {
        if self.0.is_empty() {
            return Ok(Outcome::NoSpeakers);
        }
        for (i, &id) in self.0.iter().enumerate() {
            if let Err(error) = call(id) {
                return Err(TurnFailure {
                    completed: &self.0[..i],
                    failed: id,
                    remaining: &self.0[i + 1..],
                    error,
                });
            }
        }
        Ok(Outcome::Complete)
    }
}
