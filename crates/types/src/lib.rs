// SPDX-License-Identifier: AGPL-3.0-only
//! Data shared across the run, permission and record boundaries.
//! These values describe requests and results. None grants authority.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;
#[cfg(feature = "std")]
extern crate std;

mod calls;
mod contracts;
mod door;
pub mod events;
mod journal;
pub mod judgment;
pub mod output;
pub mod structured;
pub use journal::*;
mod history;
pub use calls::*;
pub use contracts::*;
pub use door::Door;
pub use history::*;

use alloc::string::String;

/// All three names are required. The caller authenticates them before opening a run.
#[derive(Clone, Debug, Eq, Hash, PartialEq, PartialOrd, Ord)]
pub struct Owner {
    product: String,
    person: String,
    agent: String,
}

impl Owner {
    pub fn new(product: &str, person: &str, agent: &str) -> Option<Self> {
        if [product, person, agent].iter().any(|s| s.trim().is_empty()) {
            return None;
        }
        Some(Self {
            product: product.into(),
            person: person.into(),
            agent: agent.into(),
        })
    }

    pub fn product(&self) -> &str {
        &self.product
    }

    pub fn person(&self) -> &str {
        &self.person
    }

    pub fn agent(&self) -> &str {
        &self.agent
    }
}

macro_rules! numbers {
    ($($name:ident),+) => {$(
        #[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
        pub struct $name(pub u64);
    )+};
}

numbers!(RunId, ActId, MessageId, EffectId, Attempt, Generation);

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct Run {
    pub owner: Owner,
    pub id: RunId,
    pub generation: Generation,
}

/// Within an owner's scope, a reply must match all four fields.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct Ticket {
    pub run: RunId,
    pub generation: Generation,
    pub effect: EffectId,
    pub attempt: Attempt,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Kind {
    Read,
    Outward,
    Child,
}

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct SessionKey {
    pub owner: Owner,
    pub name: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct Act {
    pub id: u64,
    pub rev: u64,
    pub kind: Kind,
}

/// Arguments are the exact text used by the permission gate and journal.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct Call {
    pub act: Act,
    pub tool: String,
    pub args: String,
}

/// The tool that calls the external tool its arguments name, as
/// `{"name", "arguments"}`. Both ways to reach that tool are one operation.
pub const CALL_TOOL: &str = "call_tool";

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum ActResult {
    /// The gate stayed closed. The worker was never released.
    Blocked,
    Completed(String),
    /// Completed by repeating recorded lines. The text falls with any of them.
    Quoted {
        text: String,
        from: alloc::vec::Vec<SourceRef>,
        /// Files of those lines. The store already has the originals.
        files: alloc::vec::Vec<FileRef>,
    },
    /// Completed with files that no record names yet.
    Attached {
        text: String,
        files: alloc::vec::Vec<Attachment>,
    },
    Failed(String),
    Interrupted,
    Stopped {
        gone: bool,
        text: String,
    },
    Unknown,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Delivery {
    Immediate,
    Boundary,
    FollowUp,
}

/// A file that came with a message or a tool result. The journal holds only this reference, and
/// the session store keeps the original under its hash.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct FileRef {
    /// Lowercase hex SHA-256 of the original.
    pub sha256: String,
    pub size: u64,
    pub mime: String,
    /// The name a person knows it by. It is never used as a path.
    pub name: String,
}

/// A file on its way into a record, before the store has it.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct Attachment {
    pub name: String,
    pub mime: String,
    pub bytes: alloc::sync::Arc<[u8]>,
}

/// Who wrote a message in a chat that several people share.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct Speaker {
    /// The name the chat shows. Two people can have the same one.
    pub name: String,
    /// The account behind the name, which stays when the name changes.
    pub id: String,
    /// The host knows that this is the person the agent belongs to.
    pub owner: bool,
}

impl Speaker {
    /// The name and the account on one line, as in `Mina (4711)`.
    #[must_use]
    pub fn label(&self) -> String {
        let plain = |text: &str| {
            let text = text.replace(|c: char| c.is_control(), " ");
            let words: alloc::vec::Vec<_> = text.split_whitespace().collect();
            words.join(" ")
        };
        let (name, id) = (plain(&self.name), plain(&self.id));
        if name.is_empty() {
            return id;
        }
        alloc::format!("{name} ({id})")
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct Message {
    pub id: MessageId,
    pub delivery: Delivery,
    pub text: String,
    /// Withdrawn together with the text.
    pub files: alloc::vec::Vec<FileRef>,
    /// `None` where only one person writes, as at a terminal.
    pub speaker: Option<Speaker>,
}

impl Message {
    /// The words as a reader sees them. In a shared chat they start with who
    /// wrote them, so that several people never read as one.
    #[must_use]
    pub fn shown(&self) -> alloc::borrow::Cow<'_, str> {
        match &self.speaker {
            Some(speaker) => alloc::format!("[From {}]\n{}", speaker.label(), self.text).into(),
            None => self.text.as_str().into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shared_chat_shows_who_wrote_and_any_other_stays_as_it_was() {
        let message = |speaker| Message {
            id: MessageId(1),
            delivery: Delivery::Immediate,
            text: "Lunch?".into(),
            files: alloc::vec![],
            speaker,
        };
        let from = |name: &str, id: &str| {
            Some(Speaker {
                name: name.into(),
                id: id.into(),
                owner: false,
            })
        };
        assert_eq!(message(None).shown(), "Lunch?");
        assert_eq!(
            message(from("Mina", "7")).shown(),
            "[From Mina (7)]\nLunch?"
        );
        // The same name of two accounts, and a name that breaks the line.
        assert_ne!(
            message(from("Mina", "7")).shown(),
            message(from("Mina", "8")).shown()
        );
        assert_eq!(
            message(from("Mi\nna", "7")).shown(),
            "[From Mi na (7)]\nLunch?"
        );
        assert_eq!(message(from(" ", "7")).shown(), "[From 7]\nLunch?");
    }

    #[test]
    fn each_owner_component_is_required() {
        assert!(Owner::new("", "reader", "scribe").is_none());
        assert!(Owner::new("desk", " \t", "scribe").is_none());
        assert!(Owner::new("desk", "reader", "").is_none());
        let owner = Owner::new("desk", "reader", "scribe").unwrap();
        assert_eq!(owner.product(), "desk");
        assert_eq!(owner.person(), "reader");
        assert_eq!(owner.agent(), "scribe");
    }

    #[test]
    fn a_conversation_from_before_the_limits_were_opened_runs_without_them() {
        let old = Limits {
            turns: 128,
            ms: 300_000,
            ..Limits::OPEN
        };
        assert_eq!(old.effective(), Limits::OPEN);
        // A child had what its parent had left.
        let child = Limits {
            turns: 90,
            ..old.clone()
        };
        assert_eq!(child.effective(), Limits::OPEN);
        // What a product chose by itself stays.
        let chosen = Limits { ms: 60_000, ..old };
        assert_eq!(chosen.effective(), chosen);
    }
}
