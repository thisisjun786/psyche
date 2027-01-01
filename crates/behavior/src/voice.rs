// SPDX-License-Identifier: AGPL-3.0-only
//! The two answers of the behavior engine. [`Rules`] may shape work. [`Voice`]
//! shapes only how the agent speaks, so nothing turns one into the other and
//! whatever judges work takes `&Rules`.
//!
//! ```
//! use psys_behavior::voice::Rules;
//! fn judge_work(task: &str, rules: &Rules) -> usize {
//!     task.len() + rules.notes().len()
//! }
//! assert_eq!(judge_work("ship", &Rules::default()), 4);
//! ```
//!
//! Mood and closeness live in [`Voice`], which no such function accepts:
//!
//! ```compile_fail,E0308
//! use psys_behavior::voice::{Rules, Voice};
//! fn judge_work(task: &str, rules: &Rules) -> usize {
//!     task.len() + rules.notes().len()
//! }
//! judge_work("ship", &Voice::default());
//! ```
use psys_types::Note;

/// What work may read: the person's rules and the agent's own preferences and
/// perspective.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rules(Vec<Note>);

impl Rules {
    pub(crate) fn new(notes: Vec<Note>) -> Self {
        Self(notes)
    }

    pub fn notes(&self) -> &[Note] {
        &self.0
    }

    pub fn into_notes(self) -> Vec<Note> {
        self.0
    }
}

/// Where the agent is about to speak. Every place uses the same [`Voice`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Channel {
    Conversation,
    /// A room or a world that the agent shares with others.
    Space,
    /// A line that reaches the person outside the conversation.
    Notification,
}

/// How the agent speaks now: tone, address, mood and closeness.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Voice(Vec<Note>);

impl Voice {
    pub(crate) fn new(notes: Vec<Note>) -> Self {
        Self(notes)
    }

    pub(crate) fn and(mut self, more: Self) -> Self {
        self.0.extend(more.0);
        self
    }

    /// Notes for the conversation itself. Each leaves with what it cites.
    pub fn into_notes(self) -> Vec<Note> {
        self.0
    }

    /// The same manner as one text, for a line that somebody else writes down.
    /// Cite [`Voice::sources`] beside it.
    pub fn text(&self, channel: Channel) -> String {
        let place = match channel {
            Channel::Conversation => "You are talking with the person.",
            Channel::Space => "You are speaking in a space that you share with others.",
            Channel::Notification => {
                "You are writing one short line that the person reads outside the conversation."
            }
        };
        let notes = self.0.iter().map(|note| note.text.as_str());
        let lines: Vec<_> = [place].into_iter().chain(notes).collect();
        lines.join("\n")
    }

    /// What the text was made from.
    pub fn sources(&self) -> impl Iterator<Item = &psys_types::SourceRef> {
        self.0.iter().flat_map(|note| &note.from)
    }
}
