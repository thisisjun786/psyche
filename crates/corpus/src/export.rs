// SPDX-License-Identifier: AGPL-3.0-only
//! Chooses what to take out for training. The collection stays as it is, so the
//! same one gives a different result to each set of criteria.
use crate::{
    print::{Print, hex},
    sha256,
    terms::restricted,
};
use psys_outlets::{
    BoxFuture, Owner,
    corpus::{
        Address, Episode, Module, Observation, Origin, Original, Reaction, Signal, Step, StepKind,
        Target,
    },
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
    /// For the call of a tool, the words are its arguments as JSON.
    fn find<'a>(&'a self, store: Original, source: &'a SourceRef) -> BoxFuture<'a, Found>;

    /// The request of a model call as it was sent, at least up to the front that
    /// its receipt has the hash of. [`journal::front`](crate::journal::front)
    /// makes it again from a journal. [`Found::Here`] is the answer of a host
    /// that cannot tell, and the call then counts as not checked.
    fn prompt<'a>(&'a self, _episode: &'a Episode, _call: &'a Step) -> BoxFuture<'a, Found> {
        Box::pin(async { Found::Here })
    }

    /// Whether somebody still says these words in the conversation of this episode. An older
    /// collection copied the question of a ranking, and the copy must not outlive the line.
    /// [`Found::Gone`] leaves the ranking out, and any other answer takes the copy.
    fn question<'a>(&'a self, _episode: &'a Episode, _words: &'a str) -> BoxFuture<'a, Found> {
        Box::pin(async { Found::Here })
    }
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
    /// Leave out what came from a provider that lets no other model learn from
    /// its answers, and from a model without a name ([`restricted`]). Every
    /// file for training is made with this.
    pub learnable: bool,
}

impl Default for Criteria {
    fn default() -> Self {
        Self {
            owners: Vec::new(),
            modules: Module::ALL.iter().copied().collect(),
            origins: [Origin::Person, Origin::Agent, Origin::Engine].into(),
            generation: 0,
            routes: None,
            learnable: false,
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
            "generation": self.generation, "routes": self.routes, "learnable": self.learnable,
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

    /// Whether the answer in this step may be used.
    #[must_use]
    pub fn allows(&self, step: &Step) -> bool {
        let Some(call) = &step.call else {
            return true;
        };
        let routes = self.routes.as_ref();
        routes.is_none_or(|routes| routes.contains(call.route()))
            && !(self.learnable && restricted(step))
    }

    /// Whether any answer can be refused for who gave it.
    #[must_use]
    pub fn chooses_models(&self) -> bool {
        self.learnable || self.routes.is_some()
    }
}

/// Why a step was left out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Reason {
    Owner,
    Origin,
    Generation,
    Module,
    /// It came from a connection or model that is not allowed.
    Route,
    /// The request is not the one that the receipt has the hash of.
    Front,
    /// A text that is kept here is not the one that was put in.
    Altered,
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
            Self::Front => "front",
            Self::Altered => "altered",
            Self::Gone => "gone",
            Self::Changed => "changed",
        }
    }
}

/// One episode as a store has it, before anything is chosen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seen {
    pub observation: Observation,
    /// All that were said about it, in any order.
    pub signals: Vec<Signal>,
    /// Steps with a kept text that no longer has its hash.
    pub altered: BTreeSet<Address>,
    /// Tasks that were given away and answered by a model that is not allowed
    /// ([`barred`]).
    pub barred: BTreeSet<String>,
}

impl Seen {
    /// An episode that stands for itself.
    #[must_use]
    pub fn alone(observation: Observation) -> Self {
        Self {
            observation,
            signals: Vec::new(),
            altered: BTreeSet::new(),
            barred: BTreeSet::new(),
        }
    }
}

/// The episodes with an answer in `refused`, and every one that gave a task to
/// one of them, however deep. `given` has pairs of an episode and its task.
#[must_use]
pub fn barred(mut refused: BTreeSet<String>, given: &[(String, String)]) -> BTreeSet<String> {
    loop {
        let more = given.iter().filter(|(_, task)| refused.contains(task));
        let more: Vec<_> = more.map(|(episode, _)| episode.clone()).collect();
        let before = refused.len();
        refused.extend(more);
        if refused.len() == before {
            return refused;
        }
    }
}

/// How many requests were compared with the hash in their receipt.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Fronts {
    pub checked: u64,
    /// Taken, but the receipt had no hash or the host could not tell.
    pub unchecked: u64,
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
    /// Turns that something was left out of. What they say is not whole.
    pub gaps: BTreeSet<Option<u64>>,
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
    pub fronts: Fronts,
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

    /// Take from one episode what `criteria` allow.
    pub async fn take(&mut self, criteria: &Criteria, seen: Seen, originals: &dyn Originals) {
        let Seen {
            observation: seen,
            signals,
            altered,
            barred,
        } = seen;
        if let Err(reason) = criteria.admits(&seen) {
            *self.left_out.entry(reason).or_default() += seen.steps.len() as u64;
            return;
        }
        // What a model wrote belongs to the turn that asked it. Without an
        // allowed route the whole turn stays out, and not only the call.
        let mut refused = refused(criteria, &seen.steps, &barred);
        // The same holds for an answer to a request that is not the one sent.
        let mut gone = BTreeSet::new();
        for step in &seen.steps {
            if step.kind != StepKind::Model
                || refused.contains_key(&step.turn)
                || !criteria.modules.contains(&step.module)
            {
                continue;
            }
            match front(&seen.episode, step, originals).await {
                Front::Same => self.fronts.checked += 1,
                Front::Unknown => self.fronts.unchecked += 1,
                Front::Other => _ = refused.insert(step.turn, Reason::Front),
                Front::Gone => _ = gone.insert(step.address.clone()),
            }
        }
        let (mut steps, mut gaps) = (Vec::new(), BTreeSet::new());
        for step in seen.steps {
            let turn = refused.get(&step.turn).filter(|_| !step.kind.advises());
            let words = if !criteria.modules.contains(&step.module) {
                Err(Reason::Module)
            } else if let Some(reason) = turn {
                Err(*reason)
            } else if !criteria.allows(&step) {
                Err(Reason::Route)
            } else if altered.contains(&step.address) {
                Err(Reason::Altered)
            } else if gone.contains(&step.address) {
                Err(Reason::Gone)
            } else {
                words(&seen.episode, &step, originals).await
            };
            match words {
                Ok(words) => steps.push(Told { step, words }),
                Err(reason) => {
                    *self.left_out.entry(reason).or_default() += 1;
                    if !step.kind.advises() {
                        gaps.insert(step.turn);
                    }
                }
            }
        }
        if steps.is_empty() {
            return;
        }
        self.examples.push(Example {
            episode: seen.episode,
            signals: latest(signals, &steps),
            steps,
            gaps,
        });
    }
}

/// The turns with an answer that may not be used: of their own model, or of a
/// task that they gave away and then read the result of.
fn refused(
    criteria: &Criteria,
    steps: &[Step],
    barred: &BTreeSet<String>,
) -> BTreeMap<Option<u64>, Reason> {
    let mut refused = BTreeMap::new();
    let mut calls = BTreeSet::new();
    for step in steps {
        if step.kind == StepKind::Model && !criteria.allows(step) {
            refused.insert(step.turn, Reason::Route);
        }
        if barred.is_empty() {
            continue;
        }
        let facts = facts(step);
        let given = facts["stage"] == "delegated"
            && facts["episode"]
                .as_str()
                .is_some_and(|id| barred.contains(id));
        if given {
            refused.insert(step.turn, Reason::Route);
            calls.extend(facts["call"].as_str().map(str::to_owned));
        }
    }
    for step in steps.iter().filter(|step| step.kind == StepKind::Tool) {
        if (facts(step)["call"].as_str()).is_some_and(|call| calls.contains(call)) {
            refused.insert(step.turn, Reason::Route);
        }
    }
    refused
}

/// The short facts of a step.
pub(crate) fn facts(step: &Step) -> Value {
    serde_json::from_str(&step.body.0).unwrap_or_default()
}

enum Front {
    Same,
    Other,
    Gone,
    Unknown,
}

async fn front(episode: &Episode, call: &Step, originals: &dyn Originals) -> Front {
    let facts = facts(call);
    let len = facts["front_len"].as_u64().filter(|len| *len > 0);
    let Some((len, sent)) = len.zip(facts["front"].as_str()) else {
        return Front::Unknown;
    };
    // A call that keeps its own request needs no journal for it.
    let own = call.refs.iter().find_map(|one| match &one.target {
        Target::Text(text) if one.role == "prompt" => Some(text.clone()),
        _ => None,
    });
    let found = match own {
        Some(text) => Found::Text(text),
        None => originals.prompt(episode, call).await,
    };
    match found {
        Found::Text(text) => {
            let front = usize::try_from(len).ok();
            let front = front.and_then(|len| text.as_bytes().get(..len));
            match front.is_some_and(|front| hex(&sha256(front)) == sent) {
                true => Front::Same,
                false => Front::Other,
            }
        }
        Found::Here => Front::Unknown,
        Found::Gone => Front::Gone,
        Found::Changed => Front::Other,
    }
}

async fn words(
    episode: &Episode,
    step: &Step,
    originals: &dyn Originals,
) -> Result<Vec<Option<String>>, Reason> {
    let mut words = Vec::with_capacity(step.refs.len());
    for reference in &step.refs {
        words.push(match &reference.target {
            Target::Text(text) if step.kind == StepKind::Ranking && reference.role == "query" => {
                match originals.question(episode, text).await {
                    Found::Gone => return Err(Reason::Gone),
                    _ => Some(text.clone()),
                }
            }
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
