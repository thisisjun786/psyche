// SPDX-License-Identifier: AGPL-3.0-only
//! One sequence per session. A sequence number belongs to the durable item,
//! never to a transient stream fragment.
use crate::{
    Answer, Call, ChildFirst, ChildGrant, ChildSettled, ChildStarted, Format, Json, Lane, Message,
    Note, Receipt, RunId, Shape, Shortened, Tool,
};
use alloc::{boxed::Box, string::String, vec::Vec};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Ord, PartialOrd)]
pub struct QuestionId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuestionWhy {
    Permission,
    Unknown,
}

pub const PENDING_RESULT: &str = "Not finished. The result comes later as a message.";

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
    /// Stable line identity within the owning session.
    pub seq: u64,
    pub revision: u64,
    pub at: crate::At,
    pub run: RunId,
    pub event: Entry,
}

/// A part of a result that says the same as a part of an earlier one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Repeat {
    /// Bytes of this result, which are also one of its gaps.
    pub range: core::ops::Range<usize>,
    /// The sequence of the earlier result.
    pub of: u64,
    /// Where the same bytes start in its text.
    pub at: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    Opened(Box<Opening>),
    Loop(crate::events::Event),
    /// Arrival is durable before acknowledgement. Only Placed enters a request.
    Words(Message),
    Placed(crate::MessageId),
    Pending {
        id: String,
    },
    LateTool {
        id: String,
        text: String,
        how: How,
        view: core::ops::Range<usize>,
        /// As in `ToolResult`.
        from: Vec<crate::SourceRef>,
        /// As in `ToolResult`.
        gaps: Vec<core::ops::Range<usize>>,
        /// As in `ToolResult`.
        repeats: Vec<Repeat>,
        /// As in `ToolResult`.
        files: Vec<crate::FileRef>,
    },
    Note(String, Note),
    Answer {
        request: u64,
        attempt: u64,
        answer: Answer,
    },
    Used(Box<Receipt>),
    ToolResult {
        id: String,
        text: String,
        how: How,
        /// Half-open UTF-8 byte range within the full masked text. The writer
        /// replaces `0..usize::MAX` with [`crate::output::view`].
        view: core::ops::Range<usize>,
        /// Recorded lines that this result repeats. It falls with any of them.
        /// Empty for a result that comes from outside the record.
        from: Vec<crate::SourceRef>,
        /// Parts of `view` that a request leaves out, in order and apart from
        /// each other. The text keeps them. The writer clips them to `view`.
        gaps: Vec<core::ops::Range<usize>>,
        /// Those of `gaps` whose text an earlier result shows. A request leaves
        /// them out only while it carries that text, so they come back when a
        /// handoff or a withdrawal takes it away.
        repeats: Vec<Repeat>,
        /// Files that the model gets with the text. They go when it does.
        files: Vec<crate::FileRef>,
    },
    Question {
        why: QuestionWhy,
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
        source: crate::SourceRef,
    },
    /// Private checkpoint. Both journal positions are inclusive.
    RebuildProgress {
        target: u64,
        upto: u64,
        summary: String,
        from: Vec<crate::SourceRef>,
    },
    PlugFailed {
        plug: String,
        outlet: String,
        why: String,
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

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum How {
    Done,
    Failed,
    Blocked,
    Cut,
    Unknown,
}

impl crate::ActResult {
    /// Record the complete output. The journal masks it before applying bounds.
    pub fn into_entry(self, id: String) -> Entry {
        let mut from = Vec::new();
        let mut files = Vec::new();
        let (how, text) = match self {
            Self::Quoted {
                text,
                from: lines,
                files: named,
            } => {
                from = lines;
                files = named;
                (How::Done, text)
            }
            // Only the writer of the journal can save the contents.
            Self::Attached { text, .. } => (How::Done, text),
            Self::Blocked => (How::Blocked, "Permission denied.".into()),
            Self::Completed(text) => (How::Done, text),
            Self::Failed(text) => (How::Failed, text),
            Self::Interrupted => (How::Cut, String::new()),
            Self::Unknown => (How::Unknown, String::new()),
            Self::Stopped { gone, text } => (if gone { How::Cut } else { How::Unknown }, text),
        };
        Entry::ToolResult {
            id,
            text,
            how,
            view: 0..usize::MAX,
            from,
            gaps: Vec::new(),
            repeats: Vec::new(),
            files,
        }
    }
}
