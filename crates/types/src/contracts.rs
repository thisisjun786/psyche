// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use crate::Owner;
use alloc::{string::String, sync::Arc, vec::Vec};
use core::{
    fmt,
    sync::atomic::{AtomicBool, Ordering},
};
/// JSON text. A body is carried as text so that what was recorded and what is sent are the same bytes.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Json(pub String);
/// Milliseconds since the epoch. Time is always handed in, never read here.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Hash)]
pub struct At(pub u64);
/// Set once by the host. A plug, a model and an engine look at it between their own steps.
#[derive(Clone, Default)]
pub struct Cancel(Arc<AtomicBool>);
impl Cancel {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}
impl fmt::Debug for Cancel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Cancel({})", self.is_cancelled())
    }
}
/// Text a plug adds for the model. It is recorded once and sent as recorded ever after, never made again.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Note {
    pub text: String,
    pub from: Vec<SourceRef>,
    pub seen: Seen,
}
/// `ModelOnly` text is in the run's own record and in requests, and never in what a person reads or exports.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Seen {
    Everyone,
    ModelOnly,
}
/// A thing something was made from, at the revision that was read.
#[derive(Clone, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub struct SourceRef {
    pub id: String,
    pub revision: u64,
}

/// Names one step for good. The same work has the same key after a restart, so it is made from what the step is about
/// (its source and revision, or its slot of World time) and never from a random number or from now.
#[derive(Clone, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub struct StepKey(pub String);
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Step {
    pub engine: String,
    pub owner: Owner,
    pub key: StepKey,
    pub basis: Vec<SourceRef>,
}
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Proposal {
    pub kind: String,
    pub at: At,
    pub body: Json,
    pub made_from: Vec<SourceRef>,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Refusal {
    Stopped,
    Withdrawn,
    Changed,
    NotHeld,
    NotAllowed,
    Invalid,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Committed {
    Written(u64),
    Already(u64),
    Refused(Refusal),
}
/// It is not known whether it was written. The caller asks again with `claim`: the key makes that safe.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Unsure(pub String);
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Record {
    pub seq: u64,
    pub engine: String,
    pub owner: Owner,
    pub key: StepKey,
    pub proposal: Proposal,
}

/// An answer that must have a shape. The run asks again in the same conversation, at most `tries` times in all.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Shape {
    pub name: String,
    pub schema: Json,
    pub tries: u64,
}
/// Who goes first. `Idle` starts only when nothing else waits, and is cancelled when something else comes.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Urgency {
    Idle,
    Work,
    Person,
}
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Limits {
    pub turns: u64,
    pub retries: u64,
    pub deaths: u64,
    pub all_deaths: u64,
    pub ms: u64,
}
/// Requests that share their front. The same for every run of one kind of step: never a step's own id.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Lane(pub String);
/// A short run that opens no session. It has no field for tools, a person to ask or a place to keep its text, so it
/// can do nothing outward. Dying in it loses only the answer: the step is done again from its start.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Private {
    pub owner: Owner,
    pub label: String,
    pub lane: Lane,
    pub model: String,
    pub effort: String,
    /// The same bytes for every run of this kind. What differs goes into `input`.
    pub instructions: String,
    pub input: String,
    pub shape: Shape,
    pub urgency: Urgency,
    pub limits: Limits,
}
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum PrivateEnd {
    /// Parsed as JSON and checked against the schema. Whether it is true is for the engine and the commit seat.
    Answer(Json),
    Unreadable,
    TooLong,
    Cancelled,
    Yielded,
    ModelFailed(String),
}
pub struct Finished {
    pub end: PrivateEnd,
    pub usage: Vec<Usage>,
}
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Block {
    Text(String),
    Call {
        id: String,
        tool: String,
        args: Json,
    },
    Result {
        id: String,
        text: String,
        error: bool,
    },
    /// Signed thinking and the like: kept as it came and sent back as it came, to the same provider only.
    Opaque {
        provider: String,
        raw: Json,
    },
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Role {
    User,
    Assistant,
}
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ConversationItem {
    pub role: Role,
    pub blocks: Vec<Block>,
}
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Tool {
    pub name: String,
    pub about: String,
    pub schema: Json,
}
/// Built from the record alone. No clock, no random number, no map without an order.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Request {
    pub model: String,
    pub effort: String,
    pub lane: Lane,
    pub max_output: u32,
    pub tools: Vec<Tool>,
    pub instructions: String,
    pub messages: Vec<ConversationItem>,
    pub shape: Option<Shape>,
}
/// The bytes of one request, and where each message ends in them. The next request of the same session holds
/// `bytes[..ends.last()]` of this one unchanged, unless the record gives a `Reset` between the two.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Wire {
    pub bytes: Vec<u8>,
    pub ends: Vec<usize>,
}
/// Why the front of a request may differ from the last one. Recorded each time.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Reset {
    Shortened,
    ModelChanged,
    Withdrawn,
}
/// Every count is `None` when the provider did not report it. Not reported is not zero.
#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub struct Usage {
    pub input: Option<u64>,
    pub cache_read: Option<u64>,
    pub cache_write: Option<u64>,
    pub output: Option<u64>,
    /// The model and the account that really answered, when the gateway says so.
    pub model: Option<String>,
    pub account: Option<String>,
}
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Stop {
    Done,
    Calls,
    CutOff,
    Refused,
}
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Piece {
    Text(String),
    Block(Block),
    Usage(Usage),
    End(Stop),
}
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ModelError {
    Later { after_ms: Option<u64> },
    TooLong,
    Fatal(String),
    Cancelled,
}
