// SPDX-License-Identifier: AGPL-3.0-only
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

/// The host scores the relevance of a response to this message.
#[derive(Clone, Copy, Debug)]
pub struct FreeTurn<'a> {
    pub agent: &'a str,
    pub text: &'a str,
    pub previous: Option<&'a str>,
}

/// Independent relevance score and reaction judgment for a free speaker.
#[derive(Clone, Copy, Debug)]
pub struct Reaction {
    pub relevance: f64,
    pub warranted: bool,
}

/// Someone who can be called: an ID and a name that means them. A person with
/// several names appears once for each.
pub(crate) type Called<'a> = (&'a str, &'a str);

struct Roster<'a> {
    people: Vec<Called<'a>>,
    pool: Vec<(&'a str, f64)>,
}

/// Those of `eligible` whom the text calls by name, in the order of the text.
pub(crate) fn named<'a>(text: &str, people: &[Called<'a>], eligible: &[&str]) -> Vec<&'a str> {
    let mut called = mentions::resolve(text, people);
    called.retain(|id| eligible.contains(id));
    called
}

/// The turns since someone last spoke, or since the start.
pub(crate) fn waited(id: &str, spoke: &[&str]) -> usize {
    let since = spoke.iter().rev().position(|by| *by == id);
    since.unwrap_or(spoke.len())
}

/// Whoever of `eligible` waited longest, if that was longer than a full round of a group of
/// `size`. Two who keep calling each other by name cannot shut a third out.
pub(crate) fn overdue<'a>(
    eligible: impl IntoIterator<Item = &'a str>,
    size: usize,
    spoke: &[&str],
) -> Option<&'a str> {
    let mut waiting: Vec<_> = eligible
        .into_iter()
        .map(|id| (waited(id, spoke), id))
        .collect();
    waiting.sort_by_key(|(turns, _)| std::cmp::Reverse(*turns));
    let (turns, id) = waiting.into_iter().next()?;
    (turns > size).then_some(id)
}

/// Rank warranted reactions by relevance in (0, 1]. Equal ones keep their order.
/// Abstentions and invalid scores are omitted.
pub(crate) fn willing<'a>(
    eligible: impl IntoIterator<Item = &'a str>,
    mut score: impl FnMut(&'a str) -> Option<Reaction>,
) -> Vec<&'a str> {
    super::rank(eligible, |&agent| {
        let reaction = score(agent)?;
        reaction.warranted.then_some(reaction.relevance)
    })
}

impl<'a> Roster<'a> {
    fn take_named(&mut self, text: &str, previous: Option<&str>) -> Vec<&'a str> {
        if self.pool.len() > 1 {
            self.pool.retain(|&(id, _)| Some(id) != previous);
        }
        let mut named = Vec::new();
        for id in mentions::resolve(text, &self.people) {
            if let Some(i) = self.pool.iter().position(|&(agent, _)| agent == id) {
                named.push(self.pool.remove(i).0);
            }
        }
        named
    }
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
        let mut roster = self.roster(group);
        let mut selected = match order {
            Order::Free { text, previous } if roster.pool.len() > 1 => {
                roster.take_named(text, previous)
            }
            _ => return GroupTurns(roster.pool.into_iter().map(|(id, _)| id).collect()),
        };
        let mut pool = roster.pool;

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

    /// Keep direct addresses first. For the rest, rank warranted reactions
    /// by relevance in (0, 1]. Abstentions and invalid scores are
    /// omitted, even when that leaves the whole group silent.
    pub fn advise_turns<'a>(
        &'a self,
        group: &[Speaker<'_>],
        text: &'a str,
        previous: Option<&'a str>,
        mut score: impl FnMut(FreeTurn<'a>) -> Option<Reaction>,
    ) -> GroupTurns<'a> {
        let mut roster = self.roster(group);
        let mut named = roster.take_named(text, previous);
        named.extend(willing(
            roster.pool.into_iter().map(|(id, _)| id),
            |agent| {
                score(FreeTurn {
                    agent,
                    text,
                    previous,
                })
            },
        ));
        GroupTurns(named)
    }

    fn roster(&self, group: &[Speaker<'_>]) -> Roster<'_> {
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
            people.push((person.id.as_str(), person.name.as_str()));
            if seat.active && seat.probability > 0.0 && seat.probability <= 1.0 {
                pool.push((person.id.as_str(), seat.probability));
            }
        }
        Roster { people, pool }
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
