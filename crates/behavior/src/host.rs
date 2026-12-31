// SPDX-License-Identifier: AGPL-3.0-only
//! What a core lends the stateful parts of Pieria: a clock, its conversation,
//! its judge and a narrow view of its commit seat. No trait here can grant
//! permission, run a tool or reach another engine.
use psys_outlets::{
    BoxFuture,
    commit::Commit,
    judgment::{JudgmentOutlet, JudgmentScope},
    seat::SessionSeat,
};
use psys_types::{At, Note, SourceRef};
use std::sync::Arc;

/// The core's clock, its privacy rules and its log.
pub trait Host: Send + Sync {
    fn now(&self) -> At;

    /// Minutes east of UTC where the person is, if the core can tell.
    fn utc_offset_min(&self, at: At) -> Option<i32>;

    fn sleep(&self, ms: u64) -> BoxFuture<'_, ()>;

    /// The text as it may be kept and shown now, or `None` if nobody can tell.
    /// A core without privacy exclusions keeps the default.
    fn permitted(&self, text: &str) -> Option<String> {
        Some(text.into())
    }

    /// One line for the core's own diagnostics. It never holds a rule's text.
    fn report(&self, line: &str) {
        let _ = line;
    }
}

/// The open conversation, read from the core's own journal.
pub trait Conversation: Send + Sync {
    /// The session this one was copied from, if it is a fork.
    fn parent(&self) -> Option<String>;

    /// The person's latest message. A note cites it to stand beside it.
    fn latest(&self) -> Result<Option<SourceRef>, String>;

    /// The notes that later requests still carry, with their plug names. A
    /// note that a summary carries has lost its name.
    fn notes(&self) -> Result<Vec<(String, Note)>, String>;

    /// The agent's last finished answer. Only a rule that it quoted in a
    /// question can be approved with a plain yes. A core that cannot tell keeps
    /// the default. The agent then never asks, and the person decides in the
    /// core's own way.
    fn answered(&self) -> Result<Option<String>, String> {
        Ok(None)
    }

    /// Where the agent turned to a kind of work and the person wrote again
    /// afterwards, oldest first. With `since`, a message id, only those whose first message
    /// came after that one, or none if it is unknown. A core without such a
    /// record keeps the default.
    fn switches(&self, since: Option<&str>) -> Result<Vec<Switched>, String> {
        let _ = since;
        Ok(vec![])
    }

    /// What a judge may read of the conversation at this moment.
    fn moment(&self) -> Result<Moment, &'static str>;
}

/// The person's words and the message they came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Said {
    pub source: SourceRef,
    pub text: String,
}

/// The agent took a message for one kind of work.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Switched {
    /// The core's name for the kind, such as `code`.
    pub to: String,
    pub before: Said,
    /// What the person wrote next. A correction stands here.
    pub after: Said,
}

/// The recent conversation and the sources it came from.
#[derive(Clone, Debug, Default)]
pub struct Moment {
    /// The last recorded line, to notice that the conversation went on.
    pub through: u64,
    /// Whether an answer is still being written.
    pub answering: bool,
    /// Readable lines, oldest first. Leave out withdrawn and excluded ones.
    pub lines: Vec<String>,
    pub sources: Vec<SourceRef>,
    /// When the person last wrote.
    pub spoke: Option<At>,
}

/// The core's judge. Without one, bind an outlet that answers nothing: Pieria
/// then stays silent and proposes nothing.
pub trait Judges: Send + Sync {
    /// One snapshot of these sources. Withdrawing any of them voids the answer.
    fn snapshot(
        &self,
        visibility: String,
        sources: Vec<SourceRef>,
    ) -> (JudgmentScope, Box<dyn JudgmentOutlet>);

    /// The least certainty that counts as an answer.
    fn min_confidence(&self) -> f32;
}

/// The core's seat, narrowed to Pieria's own rows. The core alone withdraws
/// what the person said. Pieria can only erase a row of its own that a later
/// one replaced.
#[derive(Clone)]
pub struct Store(Arc<dyn SessionSeat>);

impl Store {
    pub fn new(seat: Arc<dyn SessionSeat>) -> Self {
        Self(seat)
    }

    pub(crate) fn seat(&self) -> &dyn Commit {
        self.0.as_ref()
    }

    pub(crate) async fn retire(&self, seq: u64) -> Result<(), &'static str> {
        self.0
            .withdraw_source(&crate::log::record(seq).id)
            .await
            .map_err(|_| crate::log::UNAVAILABLE)
    }
}
