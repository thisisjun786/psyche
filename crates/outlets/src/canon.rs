// SPDX-License-Identifier: AGPL-3.0-only
//! What Lachesis and Clotho keep in the canonical ledger. A record holds a
//! decision or a change, never a value that a later version would work out
//! differently. [`crate::projection`] derives the rest.
//!
//! Atropos keeps the record kinds of the recall view.
mod feeling;
pub(crate) mod older;
use crate::{
    At, Json,
    commit::{Proposal, Record, Refusal, Step},
    stream::{EngineId, StreamKind},
};
pub use feeling::{Band, Closeness, Decay, Mood, STEPS, Shade};
use psys_types::SourceRef;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The longest identifier or topic of a record, in bytes.
const NAME: usize = 256;

/// Something that was considered. It never makes this record depend on it, so
/// forgetting it leaves the record alone. It holds no words, only the identity.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Basis {
    pub id: String,
    pub revision: u64,
}

impl From<&SourceRef> for Basis {
    fn from(source: &SourceRef) -> Self {
        Self {
            id: source.id.clone(),
            revision: source.revision,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleScope {
    /// Holds in every project, for one agent.
    Conversation,
    /// Holds in one project, for all its agents.
    Project,
}

/// A rule the person approved, whole. Forgetting the talk that led to it leaves
/// the rule standing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub id: String,
    /// Raise it for a new wording. A lower or equal one changes nothing.
    pub version: u64,
    pub scope: RuleScope,
    pub text: String,
    #[serde(default)]
    pub basis: Vec<Basis>,
    /// It conflicts with another rule and waits for the person. The same version
    /// can be held and released.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub held: bool,
    /// Where it applies. Without terms it applies in its whole scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terms: Option<Terms>,
}

/// The cases a rule is for, in the words of Lachesis.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Terms {
    // In the order of their names, like every row of a view.
    /// The recipient it was first made for.
    pub home: String,
    /// What sort of correction it came from.
    pub kind: String,
    /// The only project it holds in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    pub recipient: String,
    pub task: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuleEnded {
    pub id: String,
    /// The version that no longer holds, with every earlier one.
    pub version: u64,
    /// Ends it for this recipient alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipient: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Feeling {
    /// Of one agent in its conversation.
    Mood,
    /// Of an observer toward a target.
    Closeness,
}

/// A change of mood or closeness, never the resulting level.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Shift {
    pub feeling: Feeling,
    /// Only a mood has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shade: Option<Shade>,
    /// From -[`STEPS`] to [`STEPS`].
    pub steps: i8,
    /// The rule that applies from this change to the next.
    pub decay: Decay,
    #[serde(default)]
    pub basis: Vec<Basis>,
}

/// How formally an agent speaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Register {
    Casual,
    Polite,
}

/// A change in how an observer addresses a target. It holds only what changed:
/// copying the rest would keep a name whose message was forgotten.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Address {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Drop whatever name was used so far.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub nameless: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub register: Option<Register>,
    /// How the observer had come to speak to the target, described and never quoted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub way: Option<String>,
    /// The other one's own words, not the observer's choice.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub asked: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub basis: Vec<Basis>,
}

/// One time that someone reached out first. The ID keeps a repeat from counting.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Contact {
    pub id: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Aspect {
    Name,
    Personality,
    Tone,
    /// One preference. A later one on the same topic replaces it.
    Preference,
    /// Something the agent learned about itself.
    Insight,
}

/// Something an agent became since its initial settings. It wins over them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Growth {
    pub aspect: Aspect,
    /// Only a preference has a topic. Without one it stands beside the others.
    #[serde(default)]
    pub topic: String,
    pub text: String,
    #[serde(default)]
    pub basis: Vec<Basis>,
}

/// The world as it stood before its first event. Clotho defines the contents.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LifeSetting {
    pub setting: Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reality {
    Real,
    /// A supposition about real work, such as a plan that is played through. What it comes to is
    /// a labelled proposal or question and never a fact.
    Hypothetical,
    Fiction,
}

impl Reality {
    /// What a withdrawn source does to what a space of this reality made from it, unless the
    /// space says otherwise. Only fiction keeps its events.
    #[must_use]
    pub const fn usual(self) -> Withdrawal {
        match self {
            Self::Real | Self::Hypothetical => Withdrawal::RemoveDerived,
            Self::Fiction => Withdrawal::Keep,
        }
    }

    /// Whether a space of this reality can have this policy. Work never keeps what was made from
    /// a forgotten original, and neither does a supposition about it.
    #[must_use]
    pub fn allows(self, withdrawal: Withdrawal) -> bool {
        self == Self::Fiction || withdrawal == Withdrawal::RemoveDerived
    }
}

/// What a withdrawn source does to what a space made from it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Withdrawal {
    /// It stays, and names its influences only as basis.
    Keep,
    /// It goes with the source.
    RemoveDerived,
}

/// A space comes into being. Its reality never changes afterwards.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpaceOpened {
    pub reality: Reality,
    pub withdrawal: Withdrawal,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpaceEvent {
    /// Repeated here, so that no reader can take fiction for a fact.
    pub reality: Reality,
    pub withdrawal: Withdrawal,
    pub text: String,
    /// The matter it belongs to. Once that is stopped, the event is history and no view
    /// shows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matter: Option<String>,
    #[serde(default)]
    pub basis: Vec<Basis>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ending {
    /// It rests. Opening the space again takes it up where it was.
    Stopped,
    /// It is over for good, and its ID stays taken.
    Forgotten,
}

/// A whole space or one matter in it is over. Its records and receipts stay for whoever looks
/// them up, and nothing current reads them any more.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpaceEnded {
    pub how: Ending,
    /// Only this matter. The space goes on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matter: Option<String>,
}

macro_rules! events {
    ($($name:ident = $kind:literal by $engine:ident),* $(,)?) => {
        /// Every canonical record of Lachesis and Clotho.
        #[derive(Clone, Debug, PartialEq)]
        pub enum Event { $($name($name)),* }

        impl Event {
            #[must_use]
            pub fn kind(&self) -> &'static str {
                match self { $(Self::$name(_) => $kind),* }
            }

            #[must_use]
            pub fn engine(&self) -> EngineId {
                match self { $(Self::$name(_) => EngineId::$engine),* }
            }

            /// `None` for a kind that no projection holds.
            pub fn read(kind: &str, body: &Json) -> Option<Result<Self, serde_json::Error>> {
                match kind {
                    $($kind => Some(serde_json::from_str(&body.0).map(Self::$name)),)*
                    _ => None,
                }
            }

            fn body(&self) -> Json {
                Json(match self {
                    $(Self::$name(event) => serde_json::to_string(event)),*
                }.expect("a record of plain fields"))
            }
        }
    };
}

events! {
    Rule = "lachesis_rule" by Lachesis,
    RuleEnded = "lachesis_rule_ended" by Lachesis,
    Shift = "lachesis_shift" by Lachesis,
    Address = "lachesis_address" by Lachesis,
    Contact = "lachesis_contact" by Lachesis,
    Growth = "lachesis_growth" by Lachesis,
    LifeSetting = "clotho_life_setting" by Clotho,
    SpaceOpened = "clotho_space_opened" by Clotho,
    SpaceEvent = "clotho_space_event" by Clotho,
    SpaceEnded = "clotho_space_ended" by Clotho,
}

/// What a record says to a view, and toward whom if an older kind names
/// somebody. `None` for a record that no view holds.
#[must_use]
pub fn read(record: &Record) -> Option<Result<(Option<String>, Event), serde_json::Error>> {
    let proposal = &record.proposal;
    match Event::read(&proposal.kind, &proposal.body) {
        Some(event) => Some(event.map(|event| (None, event))),
        None => older::read(record),
    }
}

fn named(text: &str) -> bool {
    !text.trim().is_empty() && text.len() <= NAME && !text.chars().any(char::is_control)
}

impl Event {
    /// A proposal that depends on nothing. Withdrawing a source leaves it alone.
    #[must_use]
    pub fn proposal(&self, at: At) -> Proposal {
        self.derived(at, Vec::new())
    }

    /// A proposal that a withdrawal of any of these sources removes.
    #[must_use]
    pub fn derived(&self, at: At, made_from: Vec<SourceRef>) -> Proposal {
        Proposal {
            kind: self.kind().into(),
            at,
            body: self.body(),
            made_from,
        }
    }

    /// Whether a stream of this kind may hold the record.
    #[must_use]
    pub fn fits(&self, stream: StreamKind) -> bool {
        use StreamKind::{Contact, Conversation, Project, Relation, Space};
        match self {
            Self::Rule(rule) => {
                stream
                    == match rule.scope {
                        RuleScope::Conversation => Conversation,
                        RuleScope::Project => Project,
                    }
            }
            Self::RuleEnded(_) => matches!(stream, Conversation | Project),
            Self::Shift(shift) => {
                stream
                    == match shift.feeling {
                        Feeling::Mood => Conversation,
                        Feeling::Closeness => Relation,
                    }
            }
            Self::Address(_) => stream == Relation,
            Self::Contact(_) => stream == Contact,
            Self::Growth(_) => stream == Conversation,
            Self::LifeSetting(_)
            | Self::SpaceOpened(_)
            | Self::SpaceEvent(_)
            | Self::SpaceEnded(_) => stream == Space,
        }
    }

    fn valid(&self) -> bool {
        let filled = |text: &str| !text.trim().is_empty();
        match self {
            Self::Rule(rule) => named(&rule.id) && rule.version > 0 && filled(&rule.text),
            Self::RuleEnded(end) => named(&end.id) && end.version > 0,
            Self::Shift(shift) => {
                shift.steps != 0
                    && (-STEPS..=STEPS).contains(&shift.steps)
                    && shift.shade.is_some() == (shift.feeling == Feeling::Mood)
            }
            Self::Address(address) => {
                let name = address.name.as_deref();
                let way = address.way.as_deref();
                name.is_none_or(filled)
                    && way.is_none_or(filled)
                    && (name.is_some()
                        || way.is_some()
                        || address.nameless
                        || address.register.is_some())
            }
            Self::Contact(contact) => named(&contact.id),
            Self::Growth(growth) => {
                filled(&growth.text)
                    && (growth.topic.is_empty()
                        || growth.aspect == Aspect::Preference && named(&growth.topic))
            }
            Self::LifeSetting(life) => life.setting.is_object(),
            Self::SpaceOpened(SpaceOpened {
                reality,
                withdrawal,
            }) => reality.allows(*withdrawal),
            Self::SpaceEvent(event) => {
                filled(&event.text)
                    && event.matter.as_deref().is_none_or(named)
                    && event.reality.allows(event.withdrawal)
            }
            // One matter that should be forgotten is withdrawn by its question.
            Self::SpaceEnded(SpaceEnded { how, matter }) => match matter {
                Some(matter) => named(matter) && *how == Ending::Stopped,
                None => true,
            },
        }
    }

    /// Records that must outlive what led to them.
    fn stands_alone(&self) -> bool {
        match self {
            Self::Rule(_)
            | Self::RuleEnded(_)
            | Self::Contact(_)
            | Self::LifeSetting(_)
            | Self::SpaceOpened(_)
            | Self::SpaceEnded(_) => true,
            Self::SpaceEvent(event) => event.withdrawal == Withdrawal::Keep,
            Self::Shift(_) | Self::Address(_) | Self::Growth(_) => false,
        }
    }
}

/// The kind of the record that creates a space.
pub const OPENED: &str = "clotho_space_opened";
/// How the kind of every record begins that needs to know its space.
pub const SPACE: &str = "clotho_space_";

/// Every seat calls this before it writes. It refuses a record that a
/// projection could not read or that sits in another scope, a rule that would
/// vanish with the talk behind it, and a record in another engine's name.
/// `engine_of` names the engine of a record number. `opened` is the body of the
/// last [`OPENED`] record of this stream that still stands, or an empty text if
/// all of them were withdrawn.
///
/// # Errors
/// The refusal for the whole batch.
pub fn admit(
    step: &Step,
    proposals: &[Proposal],
    engine_of: impl Fn(u64) -> Option<String>,
    opened: Option<&str>,
) -> Result<(), Refusal> {
    let engine = EngineId::writer(&step.engine);
    // An older name also covers working records that lean on other engines.
    let strict = EngineId::of(&step.engine).is_some();
    let in_space = |proposal: &Proposal| proposal.kind.starts_with(SPACE);
    let mut space = None;
    if let Some(body) = opened.filter(|_| proposals.iter().any(in_space)) {
        // Events can outlive a withdrawn opening, and nobody knows any more
        // whether they were real. The ID stays taken.
        let Some(Ok(Event::SpaceOpened(last))) = Event::read(OPENED, &Json(body.into())) else {
            return Err(Refusal::NotAllowed);
        };
        space = Some(last);
    }
    for proposal in proposals {
        let mut canonical = false;
        if let Some(event) = Event::read(&proposal.kind, &proposal.body) {
            canonical = true;
            let event = event.map_err(|_| Refusal::Invalid)?;
            if engine != Some(event.engine()) {
                return Err(Refusal::NotAllowed);
            }
            let fits = StreamKind::of(&step.owner).is_some_and(|stream| event.fits(stream));
            if !fits || !event.valid() {
                return Err(Refusal::Invalid);
            }
            // A space stays real or fiction. Opening it again can change its
            // withdrawal policy for later events, which have to follow it.
            match (&event, space) {
                (Event::SpaceOpened(new), Some(old)) if new.reality != old.reality => {
                    return Err(Refusal::NotAllowed);
                }
                (Event::SpaceOpened(new), _) => space = Some(*new),
                (Event::SpaceEvent(_) | Event::SpaceEnded(_), None) => {
                    return Err(Refusal::Invalid);
                }
                (Event::SpaceEvent(event), Some(space))
                    if (event.reality, event.withdrawal) != (space.reality, space.withdrawal) =>
                {
                    return Err(Refusal::Invalid);
                }
                _ => {}
            }
            if event.stands_alone() && !proposal.made_from.is_empty() {
                return Err(Refusal::NotAllowed);
            }
        }
        // A conclusion of another engine is a hint. Deriving from it could close
        // a circle, and one withdrawal would then empty all three engines.
        if (strict || canonical)
            && record_numbers(&proposal.made_from)
                .any(|seq| engine_of(seq).is_none_or(|name| name != step.engine))
        {
            return Err(Refusal::NotAllowed);
        }
    }
    Ok(())
}

/// The seat numbers among these sources.
pub fn record_numbers(sources: &[SourceRef]) -> impl Iterator<Item = u64> {
    sources
        .iter()
        .filter_map(|source| source.id.strip_prefix("record:")?.parse().ok())
}
