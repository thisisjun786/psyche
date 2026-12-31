// SPDX-License-Identifier: AGPL-3.0-only
//! Which kind of work a model call does and the settings chosen for it.
use crate::{Json, Private};
use alloc::string::String;

/// A host can choose a model, connection, thinking and output limit for each.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum CallKind {
    /// The conversation itself and delegated turns.
    Chat,
    /// Shortening a long conversation.
    Summary,
    /// Drawing memories from ended conversations.
    Extract,
    /// Comparing and reflecting on memories.
    Organize,
    /// Deducing and inducing observations about a peer.
    Dreamer,
    /// Choosing a public phrase after an answer.
    Reaction,
    /// World simulation: days, passing exchanges and everything else in it.
    World,
    /// A held meeting in World, turn by turn. A host without it uses `World`.
    WorldMeeting,
}

impl CallKind {
    pub const ALL: [Self; 8] = [
        Self::Chat,
        Self::Summary,
        Self::Extract,
        Self::Organize,
        Self::Dreamer,
        Self::Reaction,
        Self::World,
        Self::WorldMeeting,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Summary => "summary",
            Self::Extract => "extract",
            Self::Organize => "organize",
            Self::Dreamer => "dreamer",
            Self::Reaction => "reaction",
            Self::World => "world",
            Self::WorldMeeting => "world_meeting",
        }
    }

    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.name() == name)
    }
}

/// The settings an engine puts on every request of one kind.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct CallProfile {
    pub model: String,
    /// `none` disables thinking. Empty leaves the provider's default.
    pub effort: String,
    /// The provider's thinking object, such as an explicit token budget.
    pub thinking: Option<Json>,
    /// Output tokens, thinking included. `None` takes the host's limit.
    pub max_output: Option<u32>,
    /// The longest one send may take. `None` leaves it to the engine.
    pub attempt_ms: Option<u64>,
    /// The longest one request may take with all its retries. `None` leaves it to the engine.
    pub total_ms: Option<u64>,
}

impl CallProfile {
    #[must_use]
    pub fn new(model: impl Into<String>, effort: impl Into<String>) -> Self {
        Self {
            model: model.into(),
            effort: effort.into(),
            thinking: None,
            max_output: None,
            attempt_ms: None,
            total_ms: None,
        }
    }

    /// The settings a request was actually made with. Its time limits were the engine's to choose.
    #[must_use]
    pub fn of(run: &Private) -> Self {
        Self {
            model: run.model.clone(),
            effort: run.effort.clone(),
            thinking: run.thinking.clone(),
            max_output: run.max_output,
            attempt_ms: None,
            total_ms: None,
        }
    }
}
