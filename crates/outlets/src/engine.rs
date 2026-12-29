// SPDX-License-Identifier: AGPL-3.0-only
//! Outlets: named moments of a run. What a plug may give back is fixed by the type of the outlet, and so is what
//! happens when it fails, is late or is cancelled. A plug cannot change either.
use crate::{At, BoxFuture, Cancel, Owner};
use std::borrow::Cow;

/// What the host does without an answer: the plug failed, panicked, was late or gave more than `MAX_CHARS`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Without {
    DoNotStart,
    GoOn,
    Deny,
}
pub trait Outlet: 'static {
    type In: Send + Sync;
    type Out: Send;
    const NAME: &'static str;
    const WITHOUT: Without;
    /// The host waits this long, then goes on as `WITHOUT` says and never uses the answer.
    const LIMIT_MS: u64;
    /// Over this the answer is refused whole. It is never cut: half a rule is another rule.
    const MAX_CHARS: usize;
    /// On trial it may change without a new contract, so an assembly has to ask for it by name in `Plugs::trials`.
    const TRIAL: bool = false;
}
/// What a plug gives back, as far as every host has to judge it.
pub trait Answer: Send + Eq + std::fmt::Debug + 'static {
    /// The whole answer counts against `Outlet::MAX_CHARS`, in Unicode scalars.
    fn chars(&self) -> usize {
        0
    }
    /// An objection that already stands still stands beside this answer.
    fn keeps_floor(&self) -> bool {
        true
    }
}
impl Answer for () {}
impl Answer for Look {}
impl Answer for crate::model::Instructions {
    fn chars(&self) -> usize {
        self.fixed.chars().count() + self.session.chars().count()
    }
}
impl Answer for Vec<Note> {
    fn chars(&self) -> usize {
        self.iter().map(|note| note.text.chars().count()).sum()
    }
}
impl Answer for Narrow {
    fn chars(&self) -> usize {
        match self {
            Self::NoObjection => 0,
            Self::Ask(text) | Self::Deny(text) => text.chars().count(),
        }
    }
    fn keeps_floor(&self) -> bool {
        let beside = |floor: Self| floor.with(self.clone());
        matches!(beside(Self::Deny(String::new())), Self::Deny(_))
            && beside(Self::Ask(String::new())) != Self::NoObjection
    }
}
/// Lower case, without spaces or control characters. A record names a plug this way for good.
pub fn is_plug_name(name: &str) -> bool {
    !name.is_empty()
        && !name.chars().any(|c| c.is_control() || c.is_whitespace())
        && name.to_lowercase() == name
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlugError(pub String);
pub struct Cx {
    pub now: At,
    /// Minutes ahead of UTC for the person asking at `now`, if known.
    pub utc_offset_min: Option<i32>,
    pub deadline: At,
    pub cancel: Cancel,
}
/// One plug in one outlet. It only offers. It holds nothing that can write a record or run a tool.
pub trait Plug<O: Outlet>: Send + Sync {
    /// Stable, lower case, unique within an assembly. It is recorded with everything the plug adds.
    fn name(&self) -> &str;
    fn at<'a>(&'a self, input: &'a O::In, cx: &'a Cx) -> BoxFuture<'a, Result<O::Out, PlugError>>;
}

pub use psyche_types::{Note, Seen, SourceRef};
pub struct OpeningIn {
    pub owner: Owner,
    pub session: String,
}
/// Who the agent is. Asked once, when a session is first opened: a resumed session uses the recorded text.
/// Without it nothing starts, so only what the agent cannot be without belongs here.
pub struct Instructing;
impl Outlet for Instructing {
    type In = OpeningIn;
    type Out = crate::model::Instructions;
    const NAME: &'static str = "session.instructions";
    const WITHOUT: Without = Without::DoNotStart;
    const LIMIT_MS: u64 = 5_000;
    const MAX_CHARS: usize = 200_000;
}
/// What the agent should know at the start. Asked once, at the same time. Without it the session opens all the same.
pub struct Opening;
impl Outlet for Opening {
    type In = OpeningIn;
    type Out = Vec<Note>;
    const NAME: &'static str = "session.opening";
    const WITHOUT: Without = Without::GoOn;
    const LIMIT_MS: u64 = 3_000;
    const MAX_CHARS: usize = 32_000;
}
/// New words came and a request is about to be made. Notes stand right after those words, at the end.
pub struct Heard;
#[derive(Clone)]
pub struct HeardIn {
    pub owner: Owner,
    pub session: String,
    pub words: String,
}

/// Leave the words unplaced and retry selection after shortening history.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NeedsCompaction;

/// Trusted host policy between collection and recording. The request is replayed
/// through the new words. Retained notes are already in that request.
/// Active plugs use their registered names. An empty name identifies an
/// anonymous summary note. Only indices into candidates may be returned,
/// in the order they should follow those words. No write or tool authority.
pub trait SelectNotes: Sync {
    /// Check the exact revision against the entire current audience.
    fn allows(&self, input: &HeardIn, source: &SourceRef) -> bool;

    fn select(
        &self,
        input: &HeardIn,
        request: crate::model::Request,
        retained: &[(String, Note)],
        candidates: &[(String, Note)],
    ) -> Result<Vec<usize>, NeedsCompaction>;
}

impl Outlet for Heard {
    type In = HeardIn;
    type Out = Vec<Note>;
    const NAME: &'static str = "words.heard";
    const WITHOUT: Without = Without::GoOn;
    const LIMIT_MS: u64 = 1_500;
    const MAX_CHARS: usize = 32_000;
}
/// Before an act is judged. The answer can only narrow: there is no way to say "allowed", and no way to change it.
pub struct ActBefore;
pub struct ActIn {
    pub owner: Owner,
    pub session: String,
    pub tool: String,
    pub args: crate::Json,
    pub outward: bool,
}
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Narrow {
    NoObjection,
    Ask(String),
    Deny(String),
}
impl Narrow {
    /// The stricter of two answers. Of two equally strict ones the first stands.
    pub fn with(self, other: Self) -> Self {
        match (&self, &other) {
            (Self::Deny(_), _) => self,
            (_, Self::Deny(_)) => other,
            (Self::Ask(_), _) => self,
            _ => other,
        }
    }
}
impl Outlet for ActBefore {
    type In = ActIn;
    type Out = Narrow;
    const NAME: &'static str = "act.before";
    const WITHOUT: Without = Without::Deny;
    const LIMIT_MS: u64 = 2_000;
    const MAX_CHARS: usize = 2_000;
}
/// Every act of one answer has settled. Notes stand after all the results of that answer, never between them.
pub struct ActsAfter;
pub struct ActsIn {
    pub owner: Owner,
    pub session: String,
    pub settled: Vec<Settled>,
}
pub struct Settled {
    pub tool: String,
    pub how: How,
}
pub use psyche_types::How;
impl Outlet for ActsAfter {
    type In = ActsIn;
    type Out = Vec<Note>;
    const NAME: &'static str = "acts.after";
    const WITHOUT: Without = Without::GoOn;
    const LIMIT_MS: u64 = 1_500;
    const MAX_CHARS: usize = 16_000;
}
/// A long session is about to be shortened. What is given here is kept word for word beside the summary.
pub struct Shortening;
pub struct ShorteningIn {
    pub owner: Owner,
    pub session: String,
}
impl Outlet for Shortening {
    type In = ShorteningIn;
    type Out = Vec<Note>;
    const NAME: &'static str = "session.shortening";
    const WITHOUT: Without = Without::GoOn;
    const LIMIT_MS: u64 = 3_000;
    const MAX_CHARS: usize = 32_000;
}
/// A run ended, for any reason. It only says that there may be work: the notice can be lost, so an engine finds
/// its work from the last committed step and never from this.
pub struct Ended;
pub struct EndedIn {
    pub owner: Owner,
    pub session: Option<String>,
    pub label: String,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Look {
    Nothing,
    Soon,
}
impl Outlet for Ended {
    type In = EndedIn;
    type Out = Look;
    const NAME: &'static str = "run.ended";
    const WITHOUT: Without = Without::GoOn;
    const LIMIT_MS: u64 = 500;
    const MAX_CHARS: usize = 0;
}
/// A child came back. The parent already has the result; this is only told, and nothing is given back.
pub struct ChildEnded;
pub struct ChildIn {
    pub owner: Owner,
    pub parent: String,
    pub child: String,
    pub how: How,
    /// What the product gave when the child started. Psyche hands it back unread.
    pub carry: Option<crate::Json>,
}
impl Outlet for ChildEnded {
    type In = ChildIn;
    type Out = ();
    const NAME: &'static str = "child.ended";
    const WITHOUT: Without = Without::GoOn;
    const LIMIT_MS: u64 = 500;
    const MAX_CHARS: usize = 0;
}
/// A run was stopped, and what it held was told to end. `run.ended` says so too, but only once the end is certain.
/// This comes also when it is not. Nothing is given back, so a plug cannot start the run again from here.
pub struct Stopped;
pub struct StoppedIn {
    pub owner: Owner,
    pub session: String,
    /// False while a command or a child of the run may still be at work. It is said once. A later stop then tells when it is certain.
    pub confirmed: bool,
}
impl Outlet for Stopped {
    type In = StoppedIn;
    type Out = ();
    const NAME: &'static str = "run.stopped";
    const WITHOUT: Without = Without::GoOn;
    const LIMIT_MS: u64 = 500;
    const MAX_CHARS: usize = 0;
}
/// The record of an outward act now says that nobody knows whether it happened. A product can look into it or tell
/// someone. Nothing is given back: a repeat is a new act, and only the person can accept its risk.
pub struct Uncertain;
pub struct UncertainIn {
    pub owner: Owner,
    pub session: String,
    pub call_id: String,
    pub tool: String,
    /// As recorded, so a hidden value is masked.
    pub args: crate::Json,
}
impl Outlet for Uncertain {
    type In = UncertainIn;
    type Out = ();
    const NAME: &'static str = "act.uncertain";
    const WITHOUT: Without = Without::GoOn;
    const LIMIT_MS: u64 = 500;
    const MAX_CHARS: usize = 0;
}
/// A name a journal can hold and give back unchanged: ASCII letters, digits, `-`, `_` or `.`, at most 64.
pub fn is_engine_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}
/// The run stops when this plug still has no answer after its retries. Meant for `Opening` and `Heard`, whose
/// plugs are optional by default.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Required {
    /// Recorded with the run and shown when it stops. Plugs of one engine share it. See `is_engine_name`.
    pub engine: Cow<'static, str>,
    /// The wait before each retry, in milliseconds. Its length is the number of retries.
    pub retry_ms: Cow<'static, [u64]>,
    /// Required plugs are asked one by one, lowest first, and before every optional one. A plug that counts a note
    /// as delivered once it returns belongs last. Equal numbers keep the registration order.
    pub order: u8,
    /// A background worker of this engine reports its progress to the run. Only such an engine can hold back a saved
    /// answer until it reports success again. Leave it false for a plug that does all its work when asked.
    pub worker: bool,
}
impl Required {
    pub const RETRY_MS: &'static [u64] = &[50, 100];
    pub const fn engine(name: &'static str) -> Self {
        Self {
            engine: Cow::Borrowed(name),
            retry_ms: Cow::Borrowed(Self::RETRY_MS),
            order: 0,
            worker: false,
        }
    }
    pub const fn order(mut self, order: u8) -> Self {
        self.order = order;
        self
    }
    pub const fn with_worker(mut self) -> Self {
        self.worker = true;
        self
    }
}
/// What the assembly says about one plug. The host acts on this and never on the plug's name.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Declaration {
    pub required: Option<Required>,
    /// Its `Heard` notes are recalled evidence, so the host shows them to whoever checks the turn.
    pub recalls: bool,
}
/// What is plugged in. Plugs of one outlet are asked at the same time and their answers stand in this order.
#[derive(Default)]
pub struct Plugs {
    pub instructing: Vec<Box<dyn Plug<Instructing>>>,
    pub opening: Vec<Box<dyn Plug<Opening>>>,
    pub heard: Vec<Box<dyn Plug<Heard>>>,
    pub act_before: Vec<Box<dyn Plug<ActBefore>>>,
    pub acts_after: Vec<Box<dyn Plug<ActsAfter>>>,
    pub shortening: Vec<Box<dyn Plug<Shortening>>>,
    pub ended: Vec<Box<dyn Plug<Ended>>>,
    pub child_ended: Vec<Box<dyn Plug<ChildEnded>>>,
    pub stopped: Vec<Box<dyn Plug<Stopped>>>,
    pub uncertain: Vec<Box<dyn Plug<Uncertain>>>,
    /// Names of the outlets on trial that this assembly asked for. A host refuses a plug in any other one.
    pub trials: Vec<String>,
    /// By plug name. A host refuses one that names no `Opening` or `Heard` plug, and a second one for the same plug.
    pub declared: Vec<(String, Declaration)>,
}
impl Plugs {
    /// Say how the host treats a registered plug. Without this it is optional.
    pub fn declare(&mut self, plug: &str, declaration: Declaration) -> &mut Self {
        self.declared.push((plug.into(), declaration));
        self
    }
    /// The run cannot do without this plug.
    pub fn require(&mut self, plug: &str, required: Required) -> &mut Self {
        self.declare(
            plug,
            Declaration {
                required: Some(required),
                recalls: false,
            },
        )
    }
    /// Ask for an outlet on trial by its `Outlet::NAME`. The name may stay when the trial is over.
    pub fn allow_trial(&mut self, name: &str) -> &mut Self {
        self.trials.push(name.into());
        self
    }
}
