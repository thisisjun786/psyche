// SPDX-License-Identifier: AGPL-3.0-only
//! What a Core declares when it attaches the engines. A Core is whatever does
//! that, whether Psyche Core or a product's own.
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU32;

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
}

fn on() -> bool {
    true
}

impl Space {
    #[must_use]
    pub fn withdrawal(&self) -> Withdrawal {
        self.withdrawal.unwrap_or(match self.reality {
            Reality::Real => Withdrawal::RemoveDerived,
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
            if (space.reality, space.withdrawal()) == (Reality::Real, Withdrawal::Keep) {
                found.push(format!(
                    "the space {id} is real, so what it made from a withdrawn source cannot stay"
                ));
            }
        }
        found
    }
}
