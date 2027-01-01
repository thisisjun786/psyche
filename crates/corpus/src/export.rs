// SPDX-License-Identifier: AGPL-3.0-only
//! Chooses what to take out for training. The collection stays as it is, so the
//! same one gives a different result to each set of criteria.
use crate::print::Print;
use psys_outlets::{
    BoxFuture, Owner,
    corpus::{Module, Observation, Origin, Original, Reaction, Signal, Step, StepKind, Target},
    outlets::SourceRef,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};

/// What is at an address now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Found {
    Text(String),
    /// It is there and is not text, or this host has no words for it.
    Here,
    /// Somebody deleted it, or it never was here.
    Gone,
    /// It is there at another revision than the step read.
    Changed,
}

/// Where the originals stand. A host answers from its journals and files.
pub trait Originals: Send + Sync {
    fn find<'a>(&'a self, store: Original, source: &'a SourceRef) -> BoxFuture<'a, Found>;
}

/// What to take. The default is the work of people, agents and engines in real
/// use, over any route.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Criteria {
    /// Nobody in particular means everybody.
    pub owners: Vec<Owner>,
    pub modules: BTreeSet<Module>,
    pub origins: BTreeSet<Origin>,
    /// Work that came from a model which learned from a model more often than
    /// this stays out.
    pub generation: u32,
    /// The connections whose answers may be used. `None` allows every one.
    pub routes: Option<BTreeSet<String>>,
}

impl Default for Criteria {
    fn default() -> Self {
        Self {
            owners: Vec::new(),
            modules: Module::ALL.iter().copied().collect(),
            origins: [Origin::Person, Origin::Agent, Origin::Engine].into(),
            generation: 0,
            routes: None,
        }
    }
}

impl Criteria {
    /// The same criteria have the same text.
    #[must_use]
    pub fn json(&self) -> Value {
        let owners = self.owners.iter();
        let owners: BTreeSet<_> = owners
            .map(|owner| [owner.product(), owner.person(), owner.agent()])
            .collect();
        let modules: BTreeSet<_> = self.modules.iter().map(|module| module.name()).collect();
        let origins: BTreeSet<_> = self.origins.iter().map(|origin| origin.name()).collect();
        json!({
            "owners": owners, "modules": modules, "origins": origins,
            "generation": self.generation, "routes": self.routes,
        })
    }

    /// Whether anything of this episode can be taken.
    fn admits(&self, seen: &Observation) -> Result<(), Reason> {
        let episode = &seen.episode;
        if !self.owners.is_empty() && !self.owners.contains(&episode.owner) {
            return Err(Reason::Owner);
        }
        if !self.origins.contains(&episode.lineage.origin) {
            return Err(Reason::Origin);
        }
        if episode.lineage.generation > self.generation {
            return Err(Reason::Generation);
        }
        Ok(())
    }

    fn allows(&self, step: &Step) -> bool {
        match (&self.routes, &step.call) {
            (Some(routes), Some(call)) => routes.contains(call.route()),
            _ => true,
        }
    }
}

/// Why a step was left out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Reason {
    Owner,
    Origin,
    Generation,
    Module,
    Route,
    /// Its original is not there any more.
    Gone,
    /// Its original changed since.
    Changed,
}

impl Reason {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Origin => "origin",
            Self::Generation => "generation",
            Self::Module => "module",
            Self::Route => "route",
            Self::Gone => "gone",
            Self::Changed => "changed",
        }
    }
}

/// A step with the words that it refers to, in the order of its references.
/// `None` is an original without words, such as a picture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Told {
    pub step: Step,
    pub words: Vec<Option<String>>,
}

/// One episode as it is taken out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Example {
    pub episode: psys_outlets::corpus::Episode,
    pub steps: Vec<Told>,
    /// The last word on each thing that was taken somehow.
    pub signals: Vec<Signal>,
}

impl Example {
    #[must_use]
    pub fn json(&self) -> Value {
        let episode = &self.episode;
        let lineage = &episode.lineage;
        let steps = self.steps.iter().map(|told| {
            let step = &told.step;
            let refs = step.refs.iter().zip(&told.words).map(|(reference, words)| {
                let (store, source) = match &reference.target {
                    Target::Original(store, source) => (store.name(), Some(source)),
                    Target::Text(_) => ("blob", None),
                };
                json!({
                    "role": reference.role, "store": store, "words": words,
                    "address": source.map(|source| &source.id),
                    "revision": source.map(|source| source.revision),
                })
            });
            json!({
                "module": step.module.name(), "kind": step.kind.name(), "turn": step.turn,
                "route": step.call.as_ref().map(|call| call.route()),
                "model": step.call.as_ref().map(|call| call.model()),
                "outcome": step.outcome.name(), "at": step.at.0,
                "body": serde_json::from_str::<Value>(&step.body.0).unwrap_or_default(),
                "refs": refs.collect::<Vec<_>>(),
            })
        });
        let signals = self.signals.iter().map(|signal| {
            let (good, reason) = match &signal.reaction {
                Reaction::Feedback { good, reason } => (Some(good), reason.as_ref()),
                _ => (None, None),
            };
            let step = signal.step.as_ref();
            json!({
                "kind": signal.reaction.name(), "good": good, "reason": reason,
                "step": step.and_then(|about| {
                    self.steps.iter().position(|told| told.step.address == *about)
                }),
                "at": signal.at.0,
            })
        });
        json!({
            "episode": episode.id, "module": episode.module.name(), "kind": episode.kind.name(),
            "origin": lineage.origin.name(), "generation": lineage.generation,
            "replay_of": lineage.replay_of, "root": lineage.root, "job": lineage.job,
            "at": episode.at.0, "steps": steps.collect::<Vec<_>>(),
            "signals": signals.collect::<Vec<_>>(),
        })
    }
}

/// What was taken and how much was not.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Export {
    pub examples: Vec<Example>,
    /// Steps that stayed out, by the first reason for it.
    pub left_out: BTreeMap<Reason, u64>,
}

impl Export {
    #[must_use]
    pub fn steps(&self) -> u64 {
        let steps = self.examples.iter().map(|example| example.steps.len());
        steps.sum::<usize>() as u64
    }

    /// The same export has the same hash, so a frozen one can be checked later.
    #[must_use]
    pub fn fingerprint(&self) -> [u8; 32] {
        let lines = self.examples.iter().map(|one| one.json().to_string());
        lines.fold(Print::new(), Print::part).end()
    }

    /// One line of JSON for each episode.
    ///
    /// # Errors
    /// If `out` takes no more.
    pub fn write(&self, mut out: impl io::Write) -> io::Result<()> {
        for example in &self.examples {
            writeln!(out, "{}", example.json())?;
        }
        Ok(())
    }

    /// Take from one episode what `criteria` allow. `signals` are all that were
    /// said about it, in any order.
    pub async fn take(
        &mut self,
        criteria: &Criteria,
        seen: Observation,
        signals: Vec<Signal>,
        originals: &dyn Originals,
    ) {
        if let Err(reason) = criteria.admits(&seen) {
            *self.left_out.entry(reason).or_default() += seen.steps.len() as u64;
            return;
        }
        // What a model wrote belongs to the turn that asked it. Without an
        // allowed route the whole turn stays out, and not only the call.
        let calls = seen.steps.iter();
        let refused: BTreeSet<Option<u64>> = calls
            .filter(|step| step.kind == StepKind::Model && !criteria.allows(step))
            .map(|step| step.turn)
            .collect();
        let mut steps = Vec::new();
        for step in seen.steps {
            let asked = step.kind != StepKind::Judgment && refused.contains(&step.turn);
            let words = if !criteria.modules.contains(&step.module) {
                Err(Reason::Module)
            } else if asked || !criteria.allows(&step) {
                Err(Reason::Route)
            } else {
                words(&step, originals).await
            };
            match words {
                Ok(words) => steps.push(Told { step, words }),
                Err(reason) => *self.left_out.entry(reason).or_default() += 1,
            }
        }
        if steps.is_empty() {
            return;
        }
        self.examples.push(Example {
            episode: seen.episode,
            signals: latest(signals, &steps),
            steps,
        });
    }
}

async fn words(step: &Step, originals: &dyn Originals) -> Result<Vec<Option<String>>, Reason> {
    let mut words = Vec::with_capacity(step.refs.len());
    for reference in &step.refs {
        words.push(match &reference.target {
            Target::Text(text) => Some(text.clone()),
            Target::Original(store, source) => match originals.find(*store, source).await {
                Found::Text(text) => Some(text),
                Found::Here => None,
                Found::Gone => return Err(Reason::Gone),
                Found::Changed => return Err(Reason::Changed),
            },
        });
    }
    Ok(words)
}

/// The newest revision of each signal. One about a step that stayed out goes
/// with it.
fn latest(signals: Vec<Signal>, steps: &[Told]) -> Vec<Signal> {
    let mut newest: BTreeMap<String, Signal> = BTreeMap::new();
    for signal in signals {
        let known = newest.get(&signal.id);
        if known.is_none_or(|known| known.revision < signal.revision) {
            newest.insert(signal.id.clone(), signal);
        }
    }
    let here = |signal: &Signal| {
        let about = signal.step.as_ref();
        about.is_none_or(|about| steps.iter().any(|told| told.step.address == *about))
    };
    newest.into_values().filter(here).collect()
}
