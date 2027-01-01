// SPDX-License-Identifier: AGPL-3.0-only
//! What is collected to teach models later. A host hands in what happened and
//! how people took it. Neither call waits, fails or answers, so a collection
//! that is slow, full or switched off changes nothing in a conversation.
//!
//! There is no way to read here. A running agent never sees what was collected.
//!
//! ```compile_fail,E0599
//! fn look(corpus: &dyn psys_outlets::corpus::Corpus) {
//!     let _ = corpus.read("session/talk");
//! }
//! ```
use crate::{At, Json, Owner, outlets::SourceRef};
use std::borrow::Cow;

/// Hand over and go on. An implementation returns at once, without disk, network
/// or a lock that a slow store can hold.
pub trait Corpus: Send + Sync {
    fn observe(&self, seen: Observation);
    fn signal(&self, signal: Signal);
}

macro_rules! names {
    ($(#[$about:meta])* $kind:ident { $($(#[$note:meta])* $name:ident = $text:literal),* $(,)? }) => {
        $(#[$about])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum $kind { $($(#[$note])* $name),* }

        impl $kind {
            pub const ALL: &[Self] = &[$(Self::$name),*];

            /// The stored name. It never changes its meaning.
            #[must_use]
            pub const fn name(self) -> &'static str {
                match self { $(Self::$name => $text),* }
            }

            #[must_use]
            pub fn parse(name: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|one| one.name() == name)
            }
        }
    };
}

names! {
    /// Whose work a step was: the twelve modules.
    Module {
        Icarus = "icarus",
        Daedalus = "daedalus",
        Lachesis = "lachesis",
        Atropos = "atropos",
        Clotho = "clotho",
        /// Screens, and what a device saw or heard.
        Theia = "theia",
        /// Messages and voice, in and out.
        Tethys = "tethys",
        Themis = "themis",
        Mnemosyne = "mnemosyne",
        /// A call to a model that only serves a search, such as an embedding.
        Rhea = "rhea",
        Phoebe = "phoebe",
        /// The product's own code, which fills the Core Slot.
        Product = "product",
    }
}

names! {
    EpisodeKind {
        Conversation = "conversation",
        /// A task that an agent gave to another session.
        Delegation = "delegation",
        /// Background work of one engine.
        Engine = "engine",
    }
}

names! {
    /// Who caused an episode. An export tells the work of a person from what a
    /// model made or ran again.
    Origin {
        Person = "person",
        Agent = "agent",
        Engine = "engine",
        Replay = "replay",
        Synthetic = "synthetic",
    }
}

names! {
    StepKind {
        Model = "model",
        Judgment = "judgment",
        /// Texts that a model turned into vectors.
        Embedding = "embedding",
        /// Documents that a model put in order for a question.
        Ranking = "ranking",
        /// Words that came in.
        Words = "words",
        Answer = "answer",
        Tool = "tool",
        Retry = "retry",
        Compaction = "compaction",
        Stage = "stage",
        Screen = "screen",
        /// A message or a voice that was carried in or out.
        Message = "message",
        /// What an engine committed, or that it found nothing to commit.
        Decision = "decision",
    }
}

impl StepKind {
    /// Whether a model answered it, so that it has to name a route and a model.
    #[must_use]
    pub const fn asks_a_model(self) -> bool {
        matches!(
            self,
            Self::Model | Self::Judgment | Self::Embedding | Self::Ranking
        )
    }

    /// Whether it only advises. Nothing that a turn says came from its answer.
    #[must_use]
    pub const fn advises(self) -> bool {
        matches!(self, Self::Judgment | Self::Embedding | Self::Ranking)
    }
}

names! {
    Outcome {
        Done = "done",
        Failed = "failed",
        Blocked = "blocked",
        Cut = "cut",
        Unknown = "unknown",
        /// An engine looked and chose to do or say nothing.
        Silent = "silent",
        /// Considered and turned down.
        Dismissed = "dismissed",
        /// Doubt. The judge answered without enough confidence.
        Unsure = "unsure",
    }
}

names! {
    /// Where an original stands.
    Original {
        Session = "session",
        Ingest = "ingest",
        Capture = "capture",
        /// A record of the ledger.
        Record = "record",
        /// A large file by its SHA-256.
        File = "file",
        /// A version of a document in a repository.
        Git = "git",
    }
}

/// Where an episode comes from. Every episode has one from its first day.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lineage {
    pub origin: Origin,
    /// Zero for real use. Work made from the output of a model that learned from
    /// generation `n` is `n + 1`.
    pub generation: u32,
    /// The episode that this one runs again.
    pub replay_of: Option<String>,
    /// The episode at the top, which can be this one.
    pub root: String,
    /// The goal or job it belongs to.
    pub job: Option<String>,
}

impl Lineage {
    /// An episode that stands at the top of its own lineage.
    #[must_use]
    pub fn top(id: &str, origin: Origin) -> Self {
        Self {
            origin,
            generation: 0,
            replay_of: None,
            root: id.into(),
            job: None,
        }
    }

    /// Another run of `id`, which has this lineage.
    #[must_use]
    pub fn replayed(&self, id: &str) -> Self {
        Self {
            origin: Origin::Replay,
            generation: self.generation.saturating_add(1),
            replay_of: Some(id.into()),
            ..self.clone()
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Episode {
    /// Made from what it is about, never from a random number, so that the same
    /// episode has the same ID after a restart.
    pub id: String,
    pub owner: Owner,
    pub module: Module,
    pub kind: EpisodeKind,
    pub lineage: Lineage,
    pub at: At,
}

/// Which connection and model really answered. Neither is ever empty.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Called {
    route: String,
    model: String,
}

impl Called {
    /// Stands for a route or model that the record does not name. No allowed
    /// route of an export matches it by accident.
    pub const UNRECORDED: &str = "unrecorded";

    #[must_use]
    pub fn new(route: Option<&str>, model: Option<&str>) -> Self {
        let named = |name: Option<&str>| {
            let name = name.map(str::trim).filter(|name| !name.is_empty());
            name.unwrap_or(Self::UNRECORDED).to_owned()
        };
        Self {
            route: named(route),
            model: named(model),
        }
    }

    #[must_use]
    pub fn route(&self) -> &str {
        &self.route
    }

    #[must_use]
    pub fn model(&self) -> &str {
        &self.model
    }
}

/// The place a step was read from and its number there. A reader goes on after
/// the last number, and the same step has the same address for ever.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Address {
    pub stream: String,
    pub position: u64,
    /// Rises if the original changed.
    pub revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// The address of an original, which is not copied.
    Original(Original, SourceRef),
    /// Text that is stored nowhere else.
    Text(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reference {
    /// What the step did with it, such as `prompt`, `result` or `made_from`.
    pub role: Cow<'static, str>,
    pub target: Target,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    pub address: Address,
    pub module: Module,
    pub kind: StepKind,
    /// The run within a session.
    pub turn: Option<u64>,
    /// Required for everything that a model answered.
    pub call: Option<Called>,
    pub outcome: Outcome,
    /// Short facts such as counts and names. Long text belongs in `refs`.
    pub body: Json,
    pub refs: Vec<Reference>,
    pub at: At,
}

impl Step {
    /// Whether a call names its route and model, as every one has to.
    #[must_use]
    pub fn complete(&self) -> bool {
        self.call.is_some() || !self.kind.asks_a_model()
    }
}

/// Steps of one episode. The episode comes along every time, because any of
/// them can be the first that arrives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Observation {
    pub episode: Episode,
    pub steps: Vec<Step>,
}

/// How a person took what was done.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reaction {
    Accepted,
    Rejected,
    Corrected,
    Ignored,
    /// A check proved the result.
    Verified,
    /// A rating that the person gave on purpose, in a product that asks for one.
    Feedback {
        good: bool,
        /// A few words, if the person gave any.
        reason: Option<String>,
    },
}

impl Reaction {
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::Rejected => "rejected",
            Self::Corrected => "corrected",
            Self::Ignored => "ignored",
            Self::Verified => "verified",
            Self::Feedback { .. } => "feedback",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Signal {
    pub id: String,
    /// The highest revision of an ID counts. Nothing is overwritten.
    pub revision: u64,
    pub episode: String,
    /// `None` means the whole episode.
    pub step: Option<Address>,
    pub reaction: Reaction,
    pub at: At,
}

impl Signal {
    /// The one rating of a step or episode. A person who changes their mind
    /// gives a later one in its place.
    #[must_use]
    pub fn feedback(
        episode: &str,
        step: Option<Address>,
        good: bool,
        reason: Option<&str>,
        at: At,
    ) -> Self {
        let about = step.as_ref().map_or_else(
            || episode.to_owned(),
            |step| format!("{}#{}", step.stream, step.position),
        );
        let reason = reason.map(str::trim).filter(|reason| !reason.is_empty());
        Self {
            id: format!("feedback/{about}"),
            revision: at.0,
            episode: episode.into(),
            step,
            reaction: Reaction::Feedback {
                good,
                reason: reason.map(str::to_owned),
            },
            at,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_always_names_a_route_and_a_model() {
        let blank = Called::new(Some("  "), None);
        assert_eq!((blank.route(), blank.model()), ("unrecorded", "unrecorded"));
        let named = Called::new(Some("codex"), Some("gpt-6.2-sol"));
        assert_eq!((named.route(), named.model()), ("codex", "gpt-6.2-sol"));
    }

    #[test]
    fn a_replay_leads_back_to_the_work_it_repeats() {
        let first = Lineage::top("session/a", Origin::Person);
        let again = first.replayed("session/a").replayed("session/b");
        assert_eq!(again.origin, Origin::Replay);
        assert_eq!(again.generation, 2);
        assert_eq!(again.replay_of.as_deref(), Some("session/b"));
        assert_eq!(again.root, "session/a");
    }

    #[test]
    fn a_changed_mind_is_a_later_revision_of_the_same_rating() {
        let rate = |good, reason, at| Signal::feedback("session/a", None, good, reason, At(at));
        let (first, second) = (rate(true, None, 1), rate(false, Some(" too long "), 2));
        assert_eq!(first.id, second.id);
        assert!(first.revision < second.revision);
        let reason = Some("too long".into());
        assert_eq!(
            second.reaction,
            Reaction::Feedback {
                good: false,
                reason
            }
        );
    }

    #[test]
    fn stored_names_read_back() {
        for kind in StepKind::ALL {
            assert_eq!(StepKind::parse(kind.name()), Some(*kind));
        }
        for module in Module::ALL {
            assert_eq!(Module::parse(module.name()), Some(*module));
        }
        assert_eq!(Module::ALL.len(), 12);
        assert_eq!(Outcome::parse("silent"), Some(Outcome::Silent));
        assert_eq!(Module::parse("moirai"), None);
    }
}
