// SPDX-License-Identifier: AGPL-3.0-only
//! Who speaks next where three or more talk. Code keeps it fair and finite. The product is asked
//! only who has something to add, and its answer never outweighs the turn of someone who waits.
use crate::life::{
    group::{self, Called, Reaction},
    ledger::AgentId,
};
use psys_outlets::{BoxFuture, outlets::SourceRef};
use std::collections::BTreeSet;

/// What the product reads to tell whether someone should speak now.
#[derive(Clone, Copy, Debug)]
pub struct Opening<'a> {
    /// Who would speak.
    pub agent: &'a str,
    /// JSON with the question and what was said in the open. It names nobody's own evidence and
    /// nothing else that only one person knows.
    pub evidence: &'a str,
    /// Where that came from.
    pub sources: &'a [SourceRef],
}

/// Judges whether someone has something to add. Without it people speak in turn.
pub trait Floor: Send + Sync {
    /// `None` if it cannot tell. The person then waits for their turn like anyone else.
    fn reaction<'a>(&'a self, opening: Opening<'a>) -> BoxFuture<'a, Option<Reaction>>;
}

/// One turn that was taken.
#[derive(Clone, Copy, Debug)]
pub(super) struct Took<'a> {
    pub by: &'a str,
    pub say: &'a str,
    /// Nothing more to add to what was said before.
    pub done: bool,
}

/// The state of a talk before its next turn.
pub(super) struct Order<'a> {
    members: &'a [AgentId],
    turns: &'a [Took<'a>],
}

impl<'a> Order<'a> {
    pub fn new(members: &'a [AgentId], turns: &'a [Took<'a>]) -> Self {
        Self { members, turns }
    }

    /// Who may answer, those who waited longest first. Nobody answers themselves, and who had
    /// nothing to add is asked again only after someone else has added something. So a talk in
    /// which nothing new is said ends after one round.
    pub fn eligible(&self) -> Vec<&'a str> {
        let last = self.turns.iter().rposition(|turn| !turn.done);
        let passed = &self.turns[last.map_or(0, |at| at + 1)..];
        let mut out: BTreeSet<_> = passed.iter().map(|turn| turn.by).collect();
        out.extend(last.map(|at| self.turns[at].by));
        let mut left: Vec<_> = self.members.iter().map(String::as_str).collect();
        left.retain(|id| !out.contains(id));
        left.sort_by_key(|id| std::cmp::Reverse(self.waited(id)));
        left
    }

    /// The turns since someone last spoke, or since the start.
    fn waited(&self, id: &str) -> usize {
        let since = self.turns.iter().rev().position(|turn| turn.by == id);
        since.unwrap_or(self.turns.len())
    }

    /// Whoever waited for longer than a full round. Two who keep calling each other by name
    /// cannot shut a third out.
    pub fn overdue(&self) -> Option<&'a str> {
        let first = self.eligible().into_iter().next()?;
        (self.waited(first) > self.members.len()).then_some(first)
    }

    /// The one whom the last words, or the question before any, call by name.
    pub fn named(&self, question: &str, people: &[Called<'a>]) -> Option<&'a str> {
        let last = self.turns.iter().rev().find(|turn| !turn.say.is_empty());
        let text = last.map_or(question, |turn| turn.say);
        let called = group::named(text, people, &self.eligible());
        called.into_iter().next()
    }

    /// Pick by what the product said of each, in the order of [`Self::eligible`]. `None` if all
    /// of them have spoken and none has anything to add.
    pub fn pick(&self, judged: &[(&'a str, Option<Reaction>)]) -> Option<&'a str> {
        let score = |id: &str| judged.iter().find(|(agent, _)| *agent == id)?.1;
        let ids = || judged.iter().map(|(id, _)| *id);
        let unknown = || judged.iter().find(|(_, reaction)| reaction.is_none());
        let unheard = || ids().find(|id| !self.turns.iter().any(|turn| turn.by == *id));
        let willing = group::willing(ids(), score).into_iter().next();
        willing
            .or_else(|| unknown().map(|(id, _)| *id))
            .or_else(unheard)
    }
}

#[cfg(test)]
mod tests;
