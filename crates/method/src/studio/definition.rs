// SPDX-License-Identifier: AGPL-3.0-only
//! What a scenario says, and what is wrong with it. Plain data without code.
use crate::kit;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};

pub const MOST_STEPS: usize = 64;
pub const MOST_ROUNDS: u32 = 20;

/// The steps of one familiar result and the order they need.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Definition {
    /// It stays when the name changes. A schedule can use it as its own ID.
    pub id: String,
    pub name: String,
    /// Without one it runs when a person starts it.
    #[serde(default)]
    pub schedule: Option<Schedule>,
    /// What has to be there before it can be turned on.
    #[serde(default)]
    pub connections: BTreeSet<String>,
    #[serde(default)]
    pub tools: BTreeSet<String>,
    #[serde(default)]
    pub packs: BTreeSet<String>,
    /// In any order.
    pub steps: Vec<Step>,
    pub limits: Limits,
    /// A run is finished when all of them hold.
    pub until: Vec<Check>,
}

/// A time as the host's clock reads it. The clock refuses one it cannot keep.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Schedule {
    /// Minute, hour, day of month, month and day of week.
    pub expression: String,
    /// An IANA time zone.
    pub zone: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    /// How often the steps may be gone through, from 1 to [`MOST_ROUNDS`].
    pub rounds: u32,
    pub minutes: u32,
    pub tokens: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub id: String,
    /// What to do, in the person's words.
    pub task: String,
    /// The tool it works with. A step without one only thinks.
    #[serde(default)]
    pub uses: Option<String>,
    /// Steps that have to end first.
    #[serde(default)]
    pub needs: BTreeSet<String>,
    /// Names of the artifacts it leaves.
    #[serde(default)]
    pub gives: BTreeSet<String>,
    /// For a step that sends: to whom, and what.
    #[serde(default)]
    pub delivery: Option<Delivery>,
}

/// The terms of a regular delivery or a promised report. They are a proposal
/// until a person [agrees](super::Studio::agree) to them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Delivery {
    /// Recipients, by the names the host's tool takes.
    pub to: BTreeSet<String>,
    pub content: Content,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Content {
    /// These words and no others.
    Exactly(String),
    /// New words each time, made from the results of these steps alone.
    From(BTreeSet<String>),
}

/// What proves that a run reached its end.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Check {
    /// An artifact that a step gives, and that is not empty.
    Artifact(String),
    /// A statement that the host has judged.
    Judgment(String),
}

/// What a host has right now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Available {
    pub connections: BTreeSet<String>,
    pub tools: BTreeMap<String, Tool>,
    pub packs: BTreeSet<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tool {
    pub effect: Effect,
    /// The product asks a person before this tool acts. Themis never adds this.
    pub asks: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Effect {
    /// It changes nothing anywhere. A dry run uses only these tools.
    Reads,
    /// It changes something at home, such as a file.
    Writes,
    /// It delivers a message. Only this can be agreed beforehand.
    Sends,
    /// Any other act outside, such as a payment.
    Acts,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Part {
    Connection,
    Tool,
    Pack,
}

impl fmt::Display for Part {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Connection => "connection",
            Self::Tool => "tool",
            Self::Pack => "pack",
        })
    }
}

/// One thing to correct, with the name to look for.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Problem {
    #[error("{0} is blank")]
    Blank(String),
    #[error("a scenario has 1 to {MOST_STEPS} steps, and this one has {0}")]
    Steps(usize),
    #[error("a scenario goes through its steps 1 to {MOST_ROUNDS} times, and this one {0}")]
    Rounds(u32),
    #[error("the limit of {0} is zero")]
    Limit(String),
    #[error("two steps are called {0:?}")]
    Twice(String),
    #[error("step {step:?} names step {names:?}, which is not there")]
    UnknownStep { step: String, names: String },
    #[error("these steps wait for one another: {}", .0.join(", "))]
    Cycle(Vec<String>),
    #[error("nothing says when a run is finished")]
    NoEnd,
    #[error("a run ends with {0:?}, which no step gives")]
    NoArtifact(String),
    #[error("step {step:?} uses {tool:?}, which the scenario does not list")]
    Unlisted { step: String, tool: String },
    #[error("there is no {part} {name:?}")]
    Missing { part: Part, name: String },
    #[error("step {0:?} names a delivery, and its tool sends nothing")]
    NotSending(String),
    #[error("step {0:?} delivers to nobody")]
    NoRecipient(String),
    #[error("step {0:?} delivers nothing")]
    NoContent(String),
    #[error("step {step:?} delivers the result of {source_step:?} without waiting for it")]
    NotWaiting { step: String, source_step: String },
}

impl Definition {
    #[must_use]
    pub fn step(&self, id: &str) -> Option<&Step> {
        self.steps.iter().find(|step| step.id == id)
    }

    /// The end of a run as [kit checks](kit::Check), in order.
    #[must_use]
    pub fn checks(&self) -> Vec<kit::Check<'_>> {
        self.until
            .iter()
            .map(|check| match check {
                Check::Artifact(name) => kit::Check::NonEmptyArtifact(name),
                Check::Judgment(name) => kit::Check::KitJudgment(name),
            })
            .collect()
    }

    /// Everything that keeps this scenario from being turned on here. An empty
    /// list means that it can be.
    #[must_use]
    pub fn problems(&self, available: &Available) -> Vec<Problem> {
        let mut found = self.shape();
        let used = self.steps.iter().filter_map(|step| step.uses.as_ref());
        let tools: BTreeSet<_> = self.tools.iter().chain(used).collect();
        let mut missing = |part, name: &String| {
            let name = name.clone();
            found.push(Problem::Missing { part, name });
        };
        for name in self.connections.difference(&available.connections) {
            missing(Part::Connection, name);
        }
        for name in tools {
            if !available.tools.contains_key(name) {
                missing(Part::Tool, name);
            }
        }
        for name in self.packs.difference(&available.packs) {
            missing(Part::Pack, name);
        }
        for step in self.steps.iter().filter(|step| step.delivery.is_some()) {
            let tool = step.uses.as_ref().map(|name| available.tools.get(name));
            // A tool that is not there was named above.
            if !matches!(tool, Some(None))
                && tool.flatten().map(|tool| tool.effect) != Some(Effect::Sends)
            {
                found.push(Problem::NotSending(step.id.clone()));
            }
        }
        found
    }

    /// What is wrong wherever it runs.
    fn shape(&self) -> Vec<Problem> {
        let mut found = Vec::new();
        if self.name.trim().is_empty() {
            found.push(Problem::Blank("the name".into()));
        }
        if let Some(Schedule { expression, zone }) = &self.schedule
            && (expression.trim().is_empty() || zone.trim().is_empty())
        {
            found.push(Problem::Blank("the schedule".into()));
        }
        if !(1..=MOST_STEPS).contains(&self.steps.len()) {
            found.push(Problem::Steps(self.steps.len()));
        }
        if !(1..=MOST_ROUNDS).contains(&self.limits.rounds) {
            found.push(Problem::Rounds(self.limits.rounds));
        }
        if self.limits.minutes == 0 {
            found.push(Problem::Limit("minutes".into()));
        }
        if self.limits.tokens == 0 {
            found.push(Problem::Limit("tokens".into()));
        }
        let mut ids = BTreeSet::new();
        for step in &self.steps {
            if step.id.trim().is_empty() {
                found.push(Problem::Blank("the ID of a step".into()));
            } else if !ids.insert(step.id.as_str()) {
                found.push(Problem::Twice(step.id.clone()));
            }
            if step.task.trim().is_empty() {
                found.push(Problem::Blank(format!("the task of step {:?}", step.id)));
            }
        }
        for step in &self.steps {
            self.check_step(step, &mut found);
        }
        if let Some(cycle) = self.cycle() {
            found.push(Problem::Cycle(cycle));
        }
        if self.until.is_empty() {
            found.push(Problem::NoEnd);
        }
        for check in &self.until {
            match check {
                Check::Artifact(name) if !self.steps.iter().any(|s| s.gives.contains(name)) => {
                    found.push(Problem::NoArtifact(name.clone()));
                }
                Check::Judgment(text) if text.trim().is_empty() => {
                    found.push(Problem::Blank("a judgment".into()));
                }
                _ => {}
            }
        }
        found
    }

    fn check_step(&self, step: &Step, found: &mut Vec<Problem>) {
        let id = || step.id.clone();
        for name in step.needs.iter().filter(|name| self.step(name).is_none()) {
            let (step, names) = (id(), name.clone());
            found.push(Problem::UnknownStep { step, names });
        }
        if let Some(tool) = step.uses.as_ref().filter(|t| !self.tools.contains(*t)) {
            let (step, tool) = (id(), tool.clone());
            found.push(Problem::Unlisted { step, tool });
        }
        let Some(delivery) = &step.delivery else {
            return;
        };
        if delivery.to.is_empty() || delivery.to.iter().any(|to| to.trim().is_empty()) {
            found.push(Problem::NoRecipient(id()));
        }
        match &delivery.content {
            Content::Exactly(text) if text.trim().is_empty() => {
                found.push(Problem::NoContent(id()));
            }
            Content::From(steps) if steps.is_empty() => found.push(Problem::NoContent(id())),
            Content::From(steps) => {
                let before = self.before(step);
                for source in steps {
                    let (step, source) = (id(), source.clone());
                    if self.step(&source).is_none() {
                        found.push(Problem::UnknownStep {
                            step,
                            names: source,
                        });
                    } else if !before.contains_key(source.as_str()) || source == step {
                        found.push(Problem::NotWaiting {
                            step,
                            source_step: source,
                        });
                    }
                }
            }
            Content::Exactly(_) => {}
        }
    }

    /// The step and everything it waits for, directly or through others.
    fn before<'a>(&'a self, step: &'a Step) -> BTreeMap<&'a str, &'a Step> {
        let mut seen = BTreeMap::new();
        let mut open = vec![step];
        while let Some(step) = open.pop() {
            if seen.insert(step.id.as_str(), step).is_none() {
                open.extend(step.needs.iter().filter_map(|id| self.step(id)));
            }
        }
        seen
    }

    /// The steps in an order that can run. Those of a cycle, and those waiting
    /// for one, are left out.
    pub(super) fn order(&self) -> Vec<&Step> {
        let mut order: Vec<&Step> = Vec::new();
        let mut placed = BTreeSet::new();
        loop {
            let before = order.len();
            for step in &self.steps {
                let ready = |id: &String| placed.contains(id.as_str()) || self.step(id).is_none();
                if !placed.contains(step.id.as_str()) && step.needs.iter().all(ready) {
                    placed.insert(step.id.as_str());
                    order.push(step);
                }
            }
            if order.len() == before {
                return order;
            }
        }
    }

    /// The steps of one cycle, each waiting for the next.
    fn cycle(&self) -> Option<Vec<String>> {
        let done: BTreeSet<_> = self.order().iter().map(|step| step.id.as_str()).collect();
        let stuck = |id: &str| self.step(id).filter(|_| !done.contains(id));
        let mut step = self.steps.iter().find_map(|step| stuck(&step.id))?;
        let mut path: Vec<&str> = Vec::new();
        loop {
            if let Some(start) = path.iter().position(|id| *id == step.id) {
                return Some(path[start..].iter().map(|id| (*id).into()).collect());
            }
            path.push(&step.id);
            step = step.needs.iter().find_map(|id| stuck(id))?;
        }
    }

    pub(super) fn seal(&self) -> String {
        digest(self)
    }

    /// What a person agrees to with a delivery: when it goes, how it is sent
    /// and every step that shapes its content.
    pub(super) fn delivery_seal(&self, step: &Step) -> String {
        digest(&(&self.schedule, &step.id, self.before(step)))
    }
}

fn digest(value: &impl Serialize) -> String {
    let json = serde_json::to_vec(value).expect("names and numbers always serialize");
    let mut text = String::new();
    for byte in Sha256::digest(json) {
        let _ = write!(text, "{byte:02x}");
    }
    text
}
