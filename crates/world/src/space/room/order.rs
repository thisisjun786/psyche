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

/// What was said so far, for whoever tells whether it is enough.
#[derive(Clone, Copy, Debug)]
pub struct Talk<'a> {
    /// JSON with the question and what was said in the open, as in [`Opening::evidence`].
    pub evidence: &'a str,
    pub sources: &'a [SourceRef],
}

/// Judges whether someone has something to add. Without it people speak in turn.
pub trait Floor: Send + Sync {
    /// `None` if it cannot tell. The person then waits for their turn like anyone else.
    fn reaction<'a>(&'a self, opening: Opening<'a>) -> BoxFuture<'a, Option<Reaction>>;
    /// Whether everyone has come to the same answer and nothing is left to settle. It is asked
    /// once everybody spoke. Only a yes ends the talk before its last turn, and the evidence is
    /// compared all the same. `None` if it cannot tell.
    fn settled<'a>(&'a self, talk: Talk<'a>) -> BoxFuture<'a, Option<bool>> {
        let _ = talk;
        Box::pin(async { None })
    }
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
        let spoke = self.spoke();
        left.sort_by_key(|id| std::cmp::Reverse(group::waited(id, &spoke)));
        left
    }

    /// Whoever waited for longer than a full round.
    pub fn overdue(&self) -> Option<&'a str> {
        group::overdue(self.eligible(), self.members.len(), &self.spoke())
    }

    fn spoke(&self) -> Vec<&'a str> {
        self.turns.iter().map(|turn| turn.by).collect()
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
