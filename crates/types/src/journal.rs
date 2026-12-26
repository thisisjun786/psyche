// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! One sequence per session. A sequence number belongs to the durable item,
//! never to a transient stream fragment.
use crate::{
    Answer, Call, ChildFirst, ChildGrant, ChildSettled, ChildStarted, Format, Json, Lane, Message,
    Note, Receipt, RunId, Shape, Shortened, Tool,
};
use alloc::{boxed::Box, string::String, vec::Vec};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Ord, PartialOrd)]
pub struct QuestionId(pub u64);

/// The first logical entry. On resume the journal supplies every setting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Opening {
    pub affinity: crate::SessionKey,
    pub format: Format,
    pub model: String,
    pub effort: String,
    pub thinking: Option<Json>,
    pub max_output: u32,
    pub lane: Lane,
    pub fixed: String,
    pub tail: String,
    pub tools: Vec<Tool>,
    pub shape: Option<Shape>,
    pub grant: ChildGrant,
    pub parent: Option<ChildFirst>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub seq: u64,
    pub run: RunId,
    pub event: Entry,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    Opened(Box<Opening>),
    Words(Message),
    Note(Note),
    Answer {
        request: u64,
        attempt: u64,
        answer: Answer,
    },
    Used(Box<Receipt>),
    ToolResult {
        id: String,
        text: String,
        error: bool,
    },
    Question {
        id: QuestionId,
        call_id: String,
        call: Call,
    },
    QuestionClosed {
        id: QuestionId,
        yes: bool,
    },
    Shortened(Shortened),
    Withdrawn {
        source: String,
    },
    ModelChanged {
        model: String,
        format: Format,
        effort: String,
        thinking: Option<Json>,
        reason: String,
    },
    ChildStarted(ChildStarted),
    ChildSettled(ChildSettled),
    Retrying {
        after_ms: u64,
        reason: String,
    },
    Ended {
        why: String,
        answer: Option<String>,
    },
}
