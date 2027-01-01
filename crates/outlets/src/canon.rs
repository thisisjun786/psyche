// SPDX-License-Identifier: AGPL-3.0-only
//! What Lachesis and Clotho keep in the canonical ledger. A record holds a
//! decision or a change, never a value that a later version would work out
//! differently. [`crate::projection`] derives the rest.
//!
//! Atropos keeps the record kinds of the recall view.
use crate::{
    At, Json,
    commit::{Proposal, Refusal, Step},
    stream::{EngineId, StreamKind},
};
use psys_types::SourceRef;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The longest identifier or topic of a record, in bytes.
const NAME: usize = 256;
/// The largest single change of a feeling, and the largest level.
pub const FULL: i32 = 1_000;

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
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuleEnded {
    pub id: String,
    /// The version that no longer holds, with every earlier one.
    pub version: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Feeling {
    /// Of one agent in its conversation.
    Mood,
    /// Of an observer toward a target.
    Closeness,
}

/// How a level returns to zero. A stored version keeps its meaning for good.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u32", into = "u32")]
pub enum Decay {
    /// Mood halves in 12 hours and closeness in 90 days.
    V1,
}

impl From<Decay> for u32 {
    fn from(decay: Decay) -> Self {
        match decay {
            Decay::V1 => 1,
        }
    }
}

impl TryFrom<u32> for Decay {
    type Error = String;
    fn try_from(version: u32) -> Result<Self, String> {
        match version {
            1 => Ok(Self::V1),
            other => Err(format!("unknown decay rule {other}")),
        }
    }
}

impl Decay {
    /// The level after `ms`. Integers only, so every machine agrees.
    #[must_use]
    pub fn after(self, feeling: Feeling, level: i32, ms: u64) -> i32 {
        const HOUR: u64 = 3_600_000;
        let half = match (self, feeling) {
            (Self::V1, Feeling::Mood) => 12 * HOUR,
            (Self::V1, Feeling::Closeness) => 90 * 24 * HOUR,
        };
        let halvings = ms / half;
        if halvings >= 31 {
            return 0;
        }
        // Wide enough for every level and time, also outside the usual range.
        let start = i128::from(level) / (1_i128 << halvings);
        // Straight between two halvings.
        let (rest, half) = (i128::from(ms % half), i128::from(half));
        i32::try_from(start - start * rest / (2 * half)).unwrap_or_default()
    }
}

/// A change of mood or closeness, never the resulting level.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Shift {
    pub feeling: Feeling,
    /// From -1000 to 1000.
    pub delta: i32,
    /// The rule that applies from this change to the next.
    pub decay: Decay,
    #[serde(default)]
    pub basis: Vec<Basis>,
}

/// How an observer addresses a target.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Address {
    pub text: String,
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
    /// One preference, by its topic.
    Preference,
}

/// Something an agent became since its initial settings. It wins over them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Growth {
    pub aspect: Aspect,
    /// Only a preference has a topic.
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
    Fiction,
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
    #[serde(default)]
    pub basis: Vec<Basis>,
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

    fn fits(&self, stream: StreamKind) -> bool {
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
            Self::LifeSetting(_) | Self::SpaceOpened(_) | Self::SpaceEvent(_) => stream == Space,
        }
    }

    fn valid(&self) -> bool {
        let filled = |text: &str| !text.trim().is_empty();
        match self {
            Self::Rule(rule) => named(&rule.id) && rule.version > 0 && filled(&rule.text),
            Self::RuleEnded(end) => named(&end.id) && end.version > 0,
            Self::Shift(shift) => shift.delta != 0 && (-FULL..=FULL).contains(&shift.delta),
            Self::Address(address) => filled(&address.text),
            Self::Contact(contact) => named(&contact.id),
            Self::Growth(growth) => {
                filled(&growth.text)
                    && if growth.aspect == Aspect::Preference {
                        named(&growth.topic)
                    } else {
                        growth.topic.is_empty()
                    }
            }
            Self::LifeSetting(life) => life.setting.is_object(),
            // Work never keeps what was made from a forgotten original.
            Self::SpaceOpened(SpaceOpened {
                reality,
                withdrawal,
            }) => (*reality, *withdrawal) != (Reality::Real, Withdrawal::Keep),
            Self::SpaceEvent(event) => {
                filled(&event.text)
                    && (event.reality, event.withdrawal) != (Reality::Real, Withdrawal::Keep)
            }
        }
    }

    /// Records that must outlive what led to them.
    fn stands_alone(&self) -> bool {
        match self {
            Self::Rule(_)
            | Self::RuleEnded(_)
            | Self::Contact(_)
            | Self::LifeSetting(_)
            | Self::SpaceOpened(_) => true,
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
    let engine = EngineId::of(&step.engine);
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
        if let Some(event) = Event::read(&proposal.kind, &proposal.body) {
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
                (Event::SpaceEvent(_), None) => return Err(Refusal::Invalid),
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
        if engine.is_some()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_level_decays_the_same_way_every_time() {
        const HOUR: u64 = 3_600_000;
        let mood = |level, ms| Decay::V1.after(Feeling::Mood, level, ms);
        assert_eq!(mood(800, 0), 800);
        assert_eq!(mood(800, 12 * HOUR), 400);
        assert_eq!(mood(-800, 12 * HOUR), -400);
        assert_eq!(mood(800, 6 * HOUR), 600);
        assert_eq!(mood(800, 24 * HOUR), 200);
        assert_eq!(mood(800, u64::MAX), 0);
        assert_eq!(
            Decay::V1.after(Feeling::Closeness, 800, 90 * 24 * HOUR),
            400
        );
        let levels: Vec<_> = (0..100).map(|h| mood(1_000, h * HOUR)).collect();
        assert!(levels.is_sorted_by(|a, b| a >= b));
    }
}
