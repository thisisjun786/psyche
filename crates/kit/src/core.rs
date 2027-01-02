// SPDX-License-Identifier: AGPL-3.0-only
//! Settle at assembly what a Core declared: which engines it needs, which parts
//! of behavior are on and which spaces run. Nothing here depends on the kind of
//! product, and no path leads on without a needed engine.
use crate::engines::Engines;
use psys_contract::core::{
    Behavior, CLOTHO, CoreDeclaration, InitialSettings, LACHESIS, Reality, Rhythm, Space,
    Withdrawal,
};
use psys_outlets::{canon, conduct};
use psys_runtime::{Module, RunHealth};
use std::collections::BTreeMap;

/// The Core cannot start. There is no reduced arrangement to fall back to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    /// This engine is needed and not attached.
    Missing(String),
    /// The space was created with the other reality. That never changes.
    Reality(String),
    /// The declaration contradicts itself.
    Invalid(String),
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing(name) => write!(f, "the required engine {name} is missing"),
            Self::Reality(space) => {
                write!(
                    f,
                    "the space {space} cannot change between real, hypothetical and fiction"
                )
            }
            Self::Invalid(problem) => write!(f, "invalid core declaration: {problem}"),
        }
    }
}

impl std::error::Error for Refused {}

/// The person's choice for single spaces, by ID. It wins over the declaration.
pub type Switches = BTreeMap<String, bool>;

/// A Core that has every engine it needs.
#[derive(Clone, Debug)]
pub struct Assembled {
    needed: Vec<(String, Module)>,
    parts: conduct::Parts,
    rhythm: Rhythm,
    spaces: Vec<(Space, bool)>,
}

impl Assembled {
    /// `attached` lists the engines that this Core really brought, and `known`
    /// the spaces that Clotho's ledger already holds.
    ///
    /// Every attached engine that the declaration names is needed from here on.
    /// Only Clotho can be left out, while all of its spaces are fiction and off.
    ///
    /// # Errors
    /// A needed engine is not there, or the declaration cannot hold.
    pub fn new(
        declared: &CoreDeclaration,
        attached: &Engines,
        switches: &Switches,
        known: &BTreeMap<String, canon::Reality>,
    ) -> Result<Self, Refused> {
        if let Some(problem) = declared.problems().into_iter().next() {
            return Err(Refused::Invalid(problem));
        }
        let mut spaces = Vec::new();
        for space in &declared.spaces {
            let now = reality(space.reality);
            if known.get(&space.id).is_some_and(|then| *then != now) {
                return Err(Refused::Reality(space.id.clone()));
            }
            let on = switches.get(&space.id).copied().unwrap_or(space.on);
            spaces.push((space.clone(), on));
        }
        if let Some(id) = switches
            .keys()
            .find(|id| !spaces.iter().any(|(space, _)| space.id == **id))
        {
            return Err(Refused::Invalid(format!("no space {id} to switch")));
        }
        let world_off = !spaces.is_empty()
            && spaces
                .iter()
                .all(|(space, on)| !on && space.reality == Reality::Fiction);
        let mut needed = Vec::new();
        for name in &declared.engines.required {
            if name == CLOTHO && world_off {
                continue;
            }
            let module = attached
                .attached(name)
                .ok_or_else(|| Refused::Missing(name.clone()))?;
            needed.push((name.clone(), module));
        }
        for name in &declared.engines.optional {
            if name == CLOTHO && world_off {
                continue;
            }
            if let Some(module) = attached.attached(name) {
                needed.push((name.clone(), module));
            } else if (name == CLOTHO && !spaces.is_empty())
                || (name == LACHESIS && declared.needs_lachesis())
            {
                // What the Core declared cannot quietly stay away.
                return Err(Refused::Missing(name.clone()));
            }
        }
        Ok(Self {
            needed,
            parts: parts(declared),
            rhythm: declared.rhythm.clone(),
            spaces,
        })
    }

    /// The engines this run cannot go on without. Start a worker for each and
    /// for no other declared engine.
    pub fn needed(&self) -> impl Iterator<Item = &str> {
        self.needed.iter().map(|(name, _)| name.as_str())
    }

    /// The state that stops the whole run as soon as one needed engine stops.
    #[must_use]
    pub fn health(&self) -> RunHealth {
        RunHealth::new(self.needed.iter().map(|(_, module)| module.clone()))
    }

    #[must_use]
    pub fn parts(&self) -> conduct::Parts {
        self.parts
    }

    #[must_use]
    pub fn rhythm(&self) -> &Rhythm {
        &self.rhythm
    }

    /// The spaces that run, with their own settings.
    pub fn open_spaces(&self) -> impl Iterator<Item = &Space> {
        self.spaces
            .iter()
            .filter_map(|(space, on)| on.then_some(space))
    }
}

/// Where Lachesis starts for one agent. What the agent became wins over it.
#[must_use]
pub fn initial(settings: InitialSettings<'_>) -> conduct::Initial {
    conduct::Initial {
        name: settings.name.into(),
        personality: settings.personality.into(),
        tone: settings.base_tone.into(),
        preferences: settings.preferences.clone(),
    }
}

/// The record that creates a declared space.
#[must_use]
pub fn opened(space: &Space) -> canon::Event {
    canon::Event::SpaceOpened(canon::SpaceOpened {
        reality: reality(space.reality),
        withdrawal: match space.withdrawal() {
            Withdrawal::Keep => canon::Withdrawal::Keep,
            Withdrawal::RemoveDerived => canon::Withdrawal::RemoveDerived,
        },
    })
}

fn reality(reality: Reality) -> canon::Reality {
    match reality {
        Reality::Real => canon::Reality::Real,
        Reality::Hypothetical => canon::Reality::Hypothetical,
        Reality::Fiction => canon::Reality::Fiction,
    }
}

fn parts(declared: &CoreDeclaration) -> conduct::Parts {
    let on = |part| declared.behavior.contains(&part);
    conduct::Parts {
        rules: on(Behavior::RulesAndIntervention),
        growth: on(Behavior::SelfPreferenceAndGrowth),
        feelings: on(Behavior::MoodAndCloseness),
    }
}
