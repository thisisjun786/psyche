// SPDX-License-Identifier: AGPL-3.0-only
//! What a Core declares when it attaches the engines. A Core is whatever does
//! that, whether Psyche Core or a product's own.
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::num::{NonZeroU32, NonZeroU64};

/// The engine that spaces need.
pub const CLOTHO: &str = "clotho";
/// The engine that the parts of behavior need.
pub const LACHESIS: &str = "lachesis";

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CoreDeclaration {
    pub engines: EngineNeeds,
    /// The parts of behavior that are on, in any combination. No kind of
    /// product decides them.
    #[serde(default)]
    pub behavior: BTreeSet<Behavior>,
    #[serde(default)]
    pub rhythm: Rhythm,
    #[serde(default)]
    pub spaces: Vec<Space>,
    /// What one space hands to another. They belong to the Core and only go one way.
    #[serde(default)]
    pub links: Vec<Link>,
}

/// Settled when the Core is assembled. Nothing switches it while the Core runs.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EngineNeeds {
    /// Without one of these nothing starts, and a run stops when one is lost.
    #[serde(default)]
    pub required: BTreeSet<String>,
    /// The Core may be assembled without these. An attached one counts as
    /// needed from then on, so no run goes on with a part of it.
    #[serde(default)]
    pub optional: BTreeSet<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Behavior {
    /// Rules, and the judgment of when to step in.
    RulesAndIntervention,
    /// The agent's own preferences, perspective and growth.
    SelfPreferenceAndGrowth,
    /// Mood, closeness and relationships. They reach only the voice.
    MoodAndCloseness,
}

impl Behavior {
    pub const ALL: [Self; 3] = [
        Self::RulesAndIntervention,
        Self::SelfPreferenceAndGrowth,
        Self::MoodAndCloseness,
    ];
}

/// Where an agent starts. It can grow away from each of these.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InitialSettings<'a> {
    pub name: &'a str,
    pub personality: &'a str,
    pub base_tone: &'a str,
    pub preferences: &'a BTreeMap<String, String>,
}

/// Why an engine wants to speak first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason<'a> {
    Promise,
    Deadline,
    ClearMistake,
    /// A greeting or check-in, by name.
    CheckIn(&'a str),
}

/// When an engine may speak first beyond a promise, a deadline and a clear
/// mistake. Declaring nothing leaves only those three.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rhythm {
    /// Greetings and check-ins. Lachesis still judges each one.
    #[serde(default)]
    pub check_ins: Vec<CheckIn>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckIn {
    pub name: String,
    /// Hours from one time to the next.
    pub every_hours: NonZeroU32,
}

impl Rhythm {
    #[must_use]
    pub fn allows(&self, reason: Reason<'_>) -> bool {
        match reason {
            Reason::Promise | Reason::Deadline | Reason::ClearMistake => true,
            Reason::CheckIn(name) => self.check_ins.iter().any(|own| own.name == name),
        }
    }
}

/// Whether a space is taken for real. Fixed when the space is created.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reality {
    Real,
    /// A supposition about real work. What it comes to is a labelled proposal or question.
    Hypothetical,
    Fiction,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Protocol {
    /// Notice change without calling a model.
    Observe,
    /// Collect independent opinions, then compare their evidence.
    BlindRound,
    /// Run a dialogue.
    Turns,
    /// Each author revises a private draft after critique.
    DraftCritiqueRevise,
}

impl Protocol {
    #[must_use]
    pub fn calls_a_model(self) -> bool {
        self != Self::Observe
    }
}

/// What a withdrawn source does to what the space made from it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Withdrawal {
    /// The event stays and names its influences only as basis.
    Keep,
    /// A summary goes with its source.
    RemoveDerived,
}

/// What to do about times that passed while the space could not run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MissedTime {
    Skip,
    /// Catch up once, however many were missed.
    Once,
    Each,
}

impl MissedTime {
    /// How many steps are owed for `missed` times.
    #[must_use]
    pub fn owed(self, missed: u32) -> u32 {
        match self {
            Self::Skip => 0,
            Self::Once => missed.min(1),
            Self::Each => missed,
        }
    }
}

/// When a space works.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Running {
    /// Also while nobody has a conversation open.
    AlwaysOn,
    /// Only while the person has one open.
    WhenOpen,
}

/// What the model calls of one space may use up within a time. No space has one unless the Core
/// declares it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limit {
    pub calls: Option<NonZeroU64>,
    /// Read and written together, as the provider counts them.
    pub tokens: Option<NonZeroU64>,
    pub every_hours: NonZeroU32,
}

/// The model that speaks for one member of a space.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemberModel {
    pub model: String,
    /// In a word the model takes. Left out, it is the one of the space.
    pub effort: Option<String>,
}

/// Whatever one space comes to is a question for another. Each cause is handed on once.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Link {
    pub from: String,
    pub to: String,
    /// The question that the other space is asked about it.
    pub asks: String,
}

/// One space. Its settings bind no other space.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Space {
    pub id: String,
    pub reality: Reality,
    pub protocol: Protocol,
    /// Whether it starts switched on.
    #[serde(default = "on")]
    pub on: bool,
    /// Left out, fiction keeps its events and a real space removes derived text.
    pub withdrawal: Option<Withdrawal>,
    pub missed_time: MissedTime,
    /// Left out, the Core that runs it decides.
    #[serde(default)]
    pub run: Option<Running>,
    #[serde(default)]
    pub limit: Option<Limit>,
    /// By the ID of the agent. Whoever is not named speaks through the model of the space.
    #[serde(default)]
    pub models: BTreeMap<String, MemberModel>,
}

fn on() -> bool {
    true
}

impl Space {
    #[must_use]
    pub fn withdrawal(&self) -> Withdrawal {
        self.withdrawal.unwrap_or(match self.reality {
            Reality::Real | Reality::Hypothetical => Withdrawal::RemoveDerived,
            Reality::Fiction => Withdrawal::Keep,
        })
    }
}

impl CoreDeclaration {
    /// Whether a part of behavior is on or a check-in has to be judged.
    #[must_use]
    pub fn needs_lachesis(&self) -> bool {
        !self.behavior.is_empty() || !self.rhythm.check_ins.is_empty()
    }

    /// Everything that contradicts itself, as sentences for the product's author.
    #[must_use]
    pub fn problems(&self) -> Vec<String> {
        let mut found = Vec::new();
        let EngineNeeds { required, optional } = &self.engines;
        for name in required.iter().chain(optional) {
            if !super::read::is_id(name) {
                found.push(format!("invalid engine name {name:?}"));
            }
        }
        for name in required.intersection(optional) {
            found.push(format!("the engine {name} is both required and optional"));
        }
        let declared = |name: &str| required.contains(name) || optional.contains(name);
        if self.needs_lachesis() && !declared(LACHESIS) {
            found.push(format!("behavior and check-ins need the engine {LACHESIS}"));
        }
        if !self.spaces.is_empty() && !declared(CLOTHO) {
            found.push(format!("spaces need the engine {CLOTHO}"));
        }
        let mut names = BTreeSet::new();
        for CheckIn { name, .. } in &self.rhythm.check_ins {
            if !super::read::is_id(name) {
                found.push(format!("invalid check-in name {name:?}"));
            }
            if !names.insert(name) {
                found.push(format!("the check-in {name} stands twice"));
            }
        }
        let mut ids = BTreeSet::new();
        for space in &self.spaces {
            let id = &space.id;
            if !super::read::is_id(id) {
                found.push(format!("invalid space ID {id:?}"));
            }
            if !ids.insert(id) {
                found.push(format!("the space {id} stands twice"));
            }
            if space.reality != Reality::Fiction && space.withdrawal() == Withdrawal::Keep {
                found.push(format!(
                    "the space {id} is about real work, so what it made from a withdrawn source cannot stay"
                ));
            }
            if space
                .limit
                .is_some_and(|l| l.calls.is_none() && l.tokens.is_none())
            {
                found.push(format!(
                    "the limit of the space {id} names neither calls nor tokens"
                ));
            }
            if !space.models.is_empty() && !space.protocol.calls_a_model() {
                found.push(format!(
                    "the space {id} only observes, so no member has a model"
                ));
            }
            for (member, model) in &space.models {
                if !super::read::is_id(member) || model.model.trim().is_empty() {
                    found.push(format!("the space {id} names no model for {member:?}"));
                }
            }
        }
        self.wrong_links(&mut found);
        found
    }

    fn wrong_links(&self, found: &mut Vec<String>) {
        let mut pairs = BTreeSet::new();
        for Link { from, to, asks } in &self.links {
            let link = format!("the link from {from} to {to}");
            let space = |id: &String| self.spaces.iter().find(|space| space.id == *id);
            let (Some(source), Some(target)) = (space(from), space(to)) else {
                found.push(format!("{link} names a space that is not declared"));
                continue;
            };
            if asks.trim().is_empty() {
                found.push(format!("{link} asks nothing"));
            }
            if !pairs.insert((from, to)) {
                found.push(format!("{link} stands twice"));
            }
            // What is supposed or told is no cause for work, and no work enters a story.
            if source.reality != Reality::Real {
                found.push(format!("{link} starts where nothing is real"));
            }
            if target.reality == Reality::Fiction {
                found.push(format!("{link} leads into a story"));
            }
            if target.protocol == Protocol::Observe {
                found.push(format!("{link} leads to a space that asks nobody"));
            }
        }
        if self.linked_order().is_none() {
            found.push("the links between the spaces lead in a circle".into());
        }
    }

    /// The IDs of the spaces, each after all that hand something to it. `None` if the links lead
    /// in a circle.
    #[must_use]
    pub fn linked_order(&self) -> Option<Vec<&str>> {
        let mut left: Vec<_> = self.spaces.iter().map(|space| space.id.as_str()).collect();
        let mut order = Vec::new();
        while !left.is_empty() {
            let waits = |id: &str| {
                let mut before = self.links.iter().filter(|link| link.to == id);
                before.any(|link| left.contains(&link.from.as_str()))
            };
            let (later, next): (Vec<_>, Vec<_>) = left.iter().partition(|id| waits(id));
            if next.is_empty() {
                return None;
            }
            order.extend(next);
            left = later;
        }
        Some(order)
    }
}
