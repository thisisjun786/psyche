// SPDX-License-Identifier: AGPL-3.0-only
use crate::Owner;
use alloc::{string::String, sync::Arc, vec::Vec};
use core::{
    fmt,
    sync::atomic::{AtomicU8, Ordering::SeqCst},
};
#[cfg(feature = "std")]
use std::{
    pin::Pin,
    sync::Mutex,
    task::{Context, Poll, Waker},
};

/// JSON text. A body is carried as text so that what was recorded and what is sent are the same bytes.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Json(pub String);
/// Milliseconds since the epoch. Time is always handed in, never read here.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Hash)]
pub struct At(pub u64);

/// Set once by the host. A plug, a model and an engine look at it between their own steps.
#[derive(Clone, Default)]
pub struct Cancel(Arc<CancelState>);

#[derive(Default)]
struct CancelState {
    reason: AtomicU8,
    #[cfg(feature = "std")]
    waiters: Mutex<Waiters>,
}

impl Cancel {
    const CANCELLED: u8 = 1;
    const EXPIRED: u8 = 2;

    pub fn cancel(&self) {
        self.stop(Self::CANCELLED);
    }

    /// Stop at the host's deadline. The first stop reason wins.
    pub fn expire(&self) {
        self.stop(Self::EXPIRED);
    }

    pub fn expired(&self) -> bool {
        self.0.reason.load(SeqCst) == Self::EXPIRED
    }

    fn stop(&self, reason: u8) {
        if self
            .0
            .reason
            .compare_exchange(0, reason, SeqCst, SeqCst)
            .is_err()
        {
            return;
        }
        #[cfg(feature = "std")]
        {
            let wakers = {
                // Registration checks the flag under this same lock.
                let mut waiters = self.0.waiters.lock().unwrap();
                core::mem::take(&mut *waiters).slots
            };
            for waker in wakers.into_iter().flatten() {
                waker.wake();
            }
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.reason.load(SeqCst) != 0
    }

    /// Resolves immediately if cancellation has already been requested.
    #[cfg(feature = "std")]
    pub fn cancelled(&self) -> Cancelled<'_> {
        Cancelled {
            token: self,
            slot: None,
        }
    }
}

impl fmt::Debug for Cancel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Cancel({})", self.is_cancelled())
    }
}

#[cfg(feature = "std")]
#[derive(Default)]
struct Waiters {
    slots: Vec<Option<Waker>>,
    free: Vec<usize>,
}

/// A single subscription. Dropping it leaves all other subscriptions intact.
#[cfg(feature = "std")]
pub struct Cancelled<'a> {
    token: &'a Cancel,
    slot: Option<usize>,
}

#[cfg(feature = "std")]
impl Future for Cancelled<'_> {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let this = self.get_mut();
        // Waker clone, drop and wake can all run executor code. Keep them
        // outside the lock, including when a task moves to another executor.
        let waker = cx.waker().clone();
        let mut waiters = this.token.0.waiters.lock().unwrap();
        if this.token.is_cancelled() {
            return Poll::Ready(());
        }
        let slot = *this.slot.get_or_insert_with(|| {
            waiters.free.pop().unwrap_or_else(|| {
                waiters.slots.push(None);
                waiters.slots.len() - 1
            })
        });
        let old = waiters.slots[slot].replace(waker);
        drop(waiters);
        drop(old);
        Poll::Pending
    }
}

#[cfg(feature = "std")]
impl Drop for Cancelled<'_> {
    fn drop(&mut self) {
        let Some(slot) = self.slot else { return };
        let mut waiters = self.token.0.waiters.lock().unwrap();
        if self.token.is_cancelled() {
            return; // cancel() already took the whole list.
        }
        let waker = waiters.slots[slot].take();
        waiters.free.push(slot);
        drop(waiters);
        drop(waker);
    }
}

#[cfg(all(test, feature = "std"))]
#[path = "cancel_tests.rs"]
mod cancel_tests;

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
    /// Last completion number for this engine and owner, including empty steps.
    /// Zero means no completed steps. None skips the comparison.
    pub seen: Option<u64>,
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
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Committed {
    /// Record numbers in proposal order. Empty for a step without records.
    Written(Vec<u64>),
    /// The original receipt, including any records since withdrawn.
    Already(Vec<u64>),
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
impl Limits {
    /// What a conversation gets without limits of its own: as many steps and as
    /// much time as the work takes. Failures and crashes in a row still end it.
    pub const OPEN: Self = Self {
        turns: u64::MAX,
        retries: 3,
        deaths: 3,
        all_deaths: 10,
        ms: u64::MAX,
    };

    /// The limits to run under. Earlier releases recorded 128 steps and five
    /// minutes by default, for children less the steps already taken. Those
    /// conversations run like new ones, and their records stay.
    #[must_use]
    pub fn effective(&self) -> Self {
        let retired = Self {
            turns: self.turns.min(128),
            ms: 300_000,
            ..Self::OPEN
        };
        if *self == retired {
            Self::OPEN
        } else {
            self.clone()
        }
    }
}
/// Requests that share their front. The same for every run of one kind of step: never a step's own id.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Lane(pub String);
/// A short run that opens no session. It has no field for tools, a person to ask or a place to keep its text, so it
/// can do nothing outward. Dying in it loses only the answer: the step is done again from its start.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Private {
    pub looks: Vec<Look>,
    /// Pictures and other files that belong to the input. The host loads them from its store.
    pub files: Vec<crate::FileRef>,
    pub owner: Owner,
    pub label: String,
    pub lane: Lane,
    /// Lets the host choose the connection. `None` takes its default route.
    pub call: Option<crate::CallKind>,
    pub model: String,
    pub effort: String,
    /// The provider's thinking object. An effort of `none` overrides it.
    pub thinking: Option<Json>,
    /// Output tokens, thinking included. `None` takes the host's limit.
    pub max_output: Option<u32>,
    /// The longest one send may take. A slower one is cut and sent again while
    /// `limits.ms`, which covers every send and wait together, has room.
    /// `None` leaves only the total.
    pub attempt_ms: Option<u64>,
    /// The same bytes for every run of this kind. What differs goes into `input`.
    pub instructions: String,
    pub input: String,
    pub shape: Shape,
    pub urgency: Urgency,
    pub limits: Limits,
}
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum PrivateEnd {
    BudgetDeferred(BudgetStop),
    /// Parsed as JSON and checked against the schema. Whether it is true is for the engine and the commit seat.
    Answer(Json),
    Unreadable,
    TooLong,
    Cancelled,
    Yielded,
    /// The provider refused the request or the answer was still arriving
    /// when `limits.ms` elapsed. The step keeps the counted try.
    Refused(String),
    /// Local protection stopped this request. Do not retry through a provider.
    LocalPolicyBlock,
    /// The model failed or the stream broke before completion. Return the try.
    ModelFailed(String),
    /// The provider is busy and named how long to wait. Return the try.
    ModelLater {
        after_ms: u64,
    },
}
pub struct Finished {
    pub end: PrivateEnd,
    pub usage: Vec<Usage>,
}
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Block {
    Text(String),
    /// A picture, document, recording or film.
    Media {
        file: crate::FileRef,
        /// The original in Base64, filled in right before encoding. Only an
        /// inline picture, whose reference has no hash, carries it earlier.
        data: Option<Arc<str>>,
    },
    Call {
        item_id: Option<String>,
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
        model: String,
        provider: String,
        raw: Json,
    },
}
impl Block {
    /// A picture that no store holds, such as the one a probe asks about.
    pub fn inline_image(mime: impl Into<String>, base64: impl Into<Arc<str>>) -> Self {
        let data = base64.into();
        Self::Media {
            file: crate::FileRef {
                sha256: String::new(),
                size: data.len() as u64 / 4 * 3,
                mime: mime.into(),
                name: String::new(),
            },
            data: Some(data),
        }
    }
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
/// Two parts, sent in this order. Neither holds anything of today: no date, folder, mood or memory. Those are notes.
#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub struct Instructions {
    /// The same for every session of this kind of agent. The mark for the cache stands at its end.
    pub fixed: String,
    /// What differs from session to session and stays the same within one.
    pub session: String,
}
/// Which account the requests should stay on, because a cache belongs to one account. The adapter sends a salted hash
/// of it and never the name. The salt is kept with the installation, so the value is the same after a restart.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Affinity {
    Session(crate::SessionKey),
    Lane(Lane),
}
/// Built from the record alone. No clock, no random number, no map without an order.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Request {
    pub model: String,
    pub thinking: Option<Json>,
    pub effort: String,
    pub max_output: u32,
    /// With the model, the fixed instructions and the tools it makes the key of the front. Shared between sessions.
    pub lane: Lane,
    pub affinity: Affinity,
    pub tools: Vec<Tool>,
    pub instructions: Instructions,
    pub messages: Vec<ConversationItem>,
    pub shape: Option<Shape>,
}
/// One request in two forms. `bytes` is what is sent. `plain` is the same without the marks for the cache, because in
/// `anthropic-messages` the marks move to the end with every request. Messages stand last in `plain`, after all settings.
/// The rule of condition 0-2: the next request of the session begins with `plain[..ends.last()]` of this one, unless
/// the record gives a `Reset` between the two. Where the marks stand, and that there are at most four, is another test.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Wire {
    pub bytes: Vec<u8>,
    pub plain: Vec<u8>,
    /// Where each message ends in `plain`.
    pub ends: Vec<usize>,
    /// Where each mark stands, as places in `plain`. Empty when the format has none.
    pub marks: Vec<usize>,
    /// Whether this belongs to a run of its own rather than to a session. Nothing continues it after its final answer.
    pub once: bool,
}
impl Wire {
    /// Condition 0-2 for two requests that follow each other. The CI test calls this and nothing of its own.
    pub fn is_continued_by(&self, next: &Wire) -> bool {
        let end = self.ends.last().copied().unwrap_or(0);
        end > 0
            && end <= self.plain.len()
            && next.ends.contains(&end)
            && next.plain.get(..end) == self.plain.get(..end)
    }
}
/// Why the front of a request may differ from the last one. Recorded each time.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Reset {
    Shortened,
    ModelChanged,
    Withdrawn,
}
/// An HTTP reply that carried an error status instead of an answer.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct HttpFailure {
    pub status: u16,
    /// The wait the server asked for, before the caller's own bound.
    pub retry_after_ms: Option<u64>,
    /// The server turned the request away before any generation, so it used
    /// no tokens. False when that is unknown, as after a gateway timeout.
    pub declined: bool,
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
    /// The host's name for the connection that carried the request.
    pub route: Option<String>,
    /// Set only when the send ended with an HTTP error status.
    pub failure: Option<HttpFailure>,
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
/// A local admission decision, never a provider refusal.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BudgetStop {
    Tokens,
    Cost,
    Calls,
    Retries,
    Busy,
    Unconfirmed,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ModelError {
    /// No provider request was made. Keep the work pending.
    BudgetDeferred(BudgetStop),
    Later {
        after_ms: Option<u64>,
    },
    TooLong,
    /// The response structure was invalid. Retry only within the attempt budget.
    /// Only allowlisted diagnostics may leave the adapter.
    MalformedStream(&'static str),
    /// Local protection could not safely release this request or reply.
    LocalPolicyBlock,
    /// The provider read this request and would refuse the same bytes again.
    Refused(String),
    /// The model is unavailable due to its key, address, account or gateway.
    /// Also use this when the failure cannot be distinguished from a refusal.
    Fatal(String),
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Messages,
    Responses,
}
/// Prefixes the provider of reasoning that only one ChatGPT account can read.
/// The item itself keeps the Responses shape.
pub const CHATGPT_STATE: &str = "chatgpt-";
impl Format {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Messages => "anthropic-messages",
            Self::Responses => "openai-responses",
        }
    }
}
/// Ordered pieces remain available for diagnosis even if no terminal event arrived.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Answer {
    pub blocks: Vec<Block>,
    pub end: Option<Stop>,
    pub native_stop: Option<String>,
}
/// One attempt, even if cancelled. Unknown provider counts stay absent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Receipt {
    /// The provider declined the request before producing output. Keep its
    /// reported counts for diagnosis but exclude them from usage totals.
    pub rejected: bool,
    pub request: u64,
    pub attempt: u64,
    pub model: String,
    pub format: Format,
    pub sent_ms: u64,
    pub first_piece_ms: Option<u64>,
    pub ended_ms: u64,
    pub plain: Option<u64>,
    pub read: Option<u64>,
    pub written: Option<u64>,
    pub output: Option<u64>,
    pub actual_model: Option<String>,
    pub account: Option<String>,
    pub front_len: usize,
    pub front: [u8; 32],
    pub reset: Option<Reset>,
    pub miss_reason: Option<String>,
    /// What the gateway said this send cost, in US dollars, digit for digit.
    pub cost_usd: Option<String>,
    /// The error status, if the server replied with one.
    pub http_status: Option<u16>,
    /// The wait the server asked for with that status.
    pub retry_after_ms: Option<u64>,
    /// The host's name for the connection that carried the request. `None` in
    /// receipts from before it was recorded.
    pub route: Option<String>,
}

impl Receipt {
    /// The `request` of a call made beside the conversation, such as a summary
    /// prepared while it goes on. Requests of the conversation start at one.
    pub const BESIDE: u64 = 0;

    /// Whether this call was not part of the conversation. Its receipt can come
    /// at any point of the journal and says nothing about the next request.
    pub fn beside(&self) -> bool {
        self.request == Self::BESIDE
    }
}

/// HYPOTHESIS. A tool that only looks. It has no kind to set: the host runs it as a read and nothing else, so an outward
/// act or a child cannot be put here. What it may reach is decided by `Looks`, which belongs to the engine, and an
/// engine's crate knows neither tools nor a network.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Look {
    pub name: String,
    pub about: String,
    pub schema: Json,
}
/// One or more. A step with several runs is for people who must not know each other's thoughts: no run sees the input or
/// the answer of another. All answers are needed, and they become one proposal.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Runs {
    pub first: alloc::boxed::Box<Private>,
    /// HYPOTHESIS: more than one.
    pub others: Vec<Private>,
}
impl Runs {
    pub fn one(run: Private) -> Self {
        Self {
            first: alloc::boxed::Box::new(run),
            others: Vec::new(),
        }
    }
    pub fn iter(&self) -> impl Iterator<Item = &Private> {
        core::iter::once(self.first.as_ref()).chain(&self.others)
    }
}
/// A run that was really sent, and its answer.
pub struct Asked<'a> {
    pub run: &'a Private,
    pub answer: &'a Json,
}
