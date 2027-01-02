// SPDX-License-Identifier: AGPL-3.0-only
//! The Scenario Studio: make a scenario without code, try it, turn it on and off.
//!
//! It holds definitions and answers questions about them. It starts no step,
//! calls no acting tool, reads no clock and keeps no file. The core runs the
//! steps, asks [`Studio::clear`] before each act and saves every [`Kept`].
//!
//! Turning a scenario on approves nothing. Each act follows the rules of the
//! core. The one exception is a delivery whose recipients and content a person
//! agreed to beforehand with [`Studio::agree`].
mod definition;
mod official;
mod rehearsal;
pub use definition::*;
pub use official::*;
pub use rehearsal::*;

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Refused {
    #[error("there is no scenario {0:?}")]
    Unknown(String),
    #[error("a scenario is already called {0:?}")]
    Taken(String),
    #[error("{0:?} is not a name of ASCII letters, digits, '.', '_' and '-'")]
    Name(String),
    #[error("{}", .0.iter().map(ToString::to_string).collect::<Vec<_>>().join("; "))]
    Problems(Vec<Problem>),
    #[error("scenario {0:?} changed since it was tried, or was never tried")]
    Untried(String),
    #[error("the dry run of scenario {0:?} did not reach its end")]
    Failed(String),
    #[error("scenario {0:?} is not turned on")]
    Off(String),
    #[error("only a finished run can become a scenario")]
    Unfinished,
    #[error("step {0:?} does not have these terms of delivery")]
    Terms(String),
    #[error("scenario {scenario:?} has no step {step:?}")]
    NoStep { scenario: String, step: String },
}

/// One scenario as the host saves it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Kept {
    latest: Version,
    state: State,
    /// Seals of the deliveries a person agreed to, with their steps.
    agreed: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Version {
    /// From 1, raised with every revision.
    pub number: u32,
    pub definition: Definition,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// It was never turned on.
    Draft,
    /// This version runs. A later revision waits until it is turned on itself.
    On(Box<Version>),
    Off,
}

impl Kept {
    #[must_use]
    pub const fn latest(&self) -> &Version {
        &self.latest
    }

    #[must_use]
    pub const fn state(&self) -> &State {
        &self.state
    }

    /// Steps of the latest version whose delivery needs no further question.
    #[must_use]
    pub fn agreed(&self) -> Vec<&str> {
        let definition = &self.latest.definition;
        let steps = definition.steps.iter();
        steps
            .filter(|step| self.agreed.contains_key(&definition.delivery_seal(step)))
            .map(|step| step.id.as_str())
            .collect()
    }
}

/// A version pinned for one run. Later revisions leave it as it is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Run(Version);

impl Run {
    #[must_use]
    pub const fn version(&self) -> &Version {
        &self.0
    }
}

/// An act that a step is about to do, as the core sees it.
#[derive(Clone, Copy, Debug)]
pub struct Act<'a> {
    pub step: &'a str,
    pub tool: &'a str,
    pub to: &'a [&'a str],
    pub text: &'a str,
    /// The steps whose results the text was made from.
    pub from: &'a [&'a str],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Clearance {
    /// The product asks nobody about this tool.
    Open,
    /// A person agreed to this recipient and content beforehand.
    Agreed,
    /// Hold the act until the core has an approval for it.
    NeedsApproval(Why),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// The product asks before this tool acts, and nobody agreed beforehand.
    NotAgreed,
    /// It would go to someone outside the agreement.
    Recipient,
    /// It would carry something outside the agreement.
    Content,
}

/// What the core recorded of a run that has ended.
#[derive(Clone, Debug)]
pub struct Trace {
    /// The core accepted the result.
    pub finished: bool,
    /// The connections it used.
    pub connections: BTreeSet<String>,
    /// The packs it used.
    pub packs: BTreeSet<String>,
    /// The limits it ran under.
    pub limits: Limits,
    /// Every attempt in order. The last one of a step counts.
    pub steps: Vec<Traced>,
    pub until: Vec<Check>,
}

#[derive(Clone, Debug)]
pub struct Traced {
    pub step: Step,
    pub done: bool,
}

/// The scenarios of one person or product. It starts empty.
#[derive(Clone, Debug, Default)]
pub struct Studio(BTreeMap<String, Kept>);

/// Open it again from what the host saved.
impl FromIterator<Kept> for Studio {
    fn from_iter<T: IntoIterator<Item = Kept>>(kept: T) -> Self {
        let by_id = |kept: Kept| (kept.latest.definition.id.clone(), kept);
        Self(kept.into_iter().map(by_id).collect())
    }
}

impl Studio {
    pub fn list(&self) -> impl Iterator<Item = &Kept> {
        self.0.values()
    }

    /// # Errors
    /// Fails if there is no such scenario.
    pub fn get(&self, id: &str) -> Result<&Kept, Refused> {
        self.0.get(id).ok_or_else(|| Refused::Unknown(id.into()))
    }

    fn change(&mut self, id: &str) -> Result<&mut Kept, Refused> {
        self.0
            .get_mut(id)
            .ok_or_else(|| Refused::Unknown(id.into()))
    }

    /// Keep a new scenario. It may still have problems, and it runs nowhere.
    ///
    /// # Errors
    /// Fails if the ID is taken or is not a name.
    pub fn draft(&mut self, definition: Definition) -> Result<&Kept, Refused> {
        let id = definition.id.clone();
        if !crate::format::named(&id) {
            return Err(Refused::Name(id));
        }
        if self.0.contains_key(&id) {
            return Err(Refused::Taken(id));
        }
        let number = 1;
        let kept = Kept {
            latest: Version { number, definition },
            state: State::Draft,
            agreed: BTreeMap::new(),
        };
        Ok(self.0.entry(id).or_insert(kept))
    }

    /// Draft a scenario from a run that went well. Steps that did not end well
    /// are left out, and whoever waited for them waits for what they needed.
    /// An approval given during that run does not come along.
    ///
    /// # Errors
    /// Fails if the run was not accepted, and like [`Self::draft`].
    pub fn from_run(&mut self, id: &str, name: &str, trace: &Trace) -> Result<&Kept, Refused> {
        if !trace.finished {
            return Err(Refused::Unfinished);
        }
        let mut last: BTreeMap<&str, &Traced> = BTreeMap::new();
        let mut order = Vec::new();
        for traced in &trace.steps {
            if last.insert(&traced.step.id, traced).is_none() {
                order.push(traced.step.id.as_str());
            }
        }
        let steps: Vec<Step> = order
            .iter()
            .map(|id| last[id])
            .filter(|traced| traced.done)
            .map(|traced| {
                let mut step = traced.step.clone();
                step.needs.clear();
                let mut seen = BTreeSet::new();
                let mut open: Vec<_> = traced.step.needs.iter().collect();
                while let Some(need) = open.pop() {
                    match last.get(need.as_str()) {
                        Some(other) if !other.done => {
                            if seen.insert(need) {
                                open.extend(&other.step.needs);
                            }
                        }
                        // Keep an unknown name, so that the check can report it.
                        _ => {
                            step.needs.insert(need.clone());
                        }
                    }
                }
                step
            })
            .collect();
        self.draft(Definition {
            id: id.into(),
            name: name.into(),
            schedule: None,
            connections: trace.connections.clone(),
            tools: steps.iter().filter_map(|step| step.uses.clone()).collect(),
            packs: trace.packs.clone(),
            steps,
            limits: trace.limits.clone(),
            until: trace.until.clone(),
        })
    }

    /// Everything to correct before the latest version can be turned on here.
    ///
    /// # Errors
    /// Fails if there is no such scenario.
    pub fn validate(&self, id: &str, available: &Available) -> Result<Vec<Problem>, Refused> {
        Ok(self.get(id)?.latest.definition.problems(available))
    }

    /// Try the latest version. Steps that read or think go to `probe`. Steps
    /// that would write, send or act are shown and never run.
    ///
    /// # Errors
    /// Fails if [`Self::validate`] finds a problem.
    pub async fn dry_run(
        &self,
        id: &str,
        available: &Available,
        probe: &dyn Probe,
    ) -> Result<Rehearsal, Refused> {
        let definition = &self.get(id)?.latest.definition;
        sound(definition, available)?;
        Ok(rehearse(definition, available, probe).await)
    }

    /// Record that a person agreed to exactly these terms of one delivery in
    /// the latest version. Call this only on the person's own answer, never on
    /// a model's. A change to the schedule, to the step or to a step before it
    /// needs a new agreement. Other steps can change freely.
    ///
    /// # Errors
    /// Fails if the step does not have these terms now.
    pub fn agree(&mut self, id: &str, step: &str, seen: &Delivery) -> Result<(), Refused> {
        let kept = self.change(id)?;
        let definition = &kept.latest.definition;
        let same = |found: &&Step| found.delivery.as_ref() == Some(seen);
        let found = definition.step(step).filter(same);
        let found = found.ok_or_else(|| Refused::Terms(step.into()))?;
        let seal = definition.delivery_seal(found);
        kept.agreed.insert(seal, step.into());
        Ok(())
    }

    /// Take an agreement back. It also counts for a run that is under way.
    ///
    /// # Errors
    /// Fails if there is no such scenario.
    pub fn take_back(&mut self, id: &str, step: &str) -> Result<(), Refused> {
        self.change(id)?.agreed.retain(|_, of| of != step);
        Ok(())
    }

    /// Turn the latest version on. Nothing starts and nothing is approved.
    ///
    /// # Errors
    /// Fails if something is missing here, or if this version has no dry run
    /// that reached its end.
    pub fn activate(
        &mut self,
        id: &str,
        available: &Available,
        rehearsal: &Rehearsal,
    ) -> Result<(), Refused> {
        let kept = self.change(id)?;
        let definition = &kept.latest.definition;
        sound(definition, available)?;
        if rehearsal.seal != definition.seal() {
            return Err(Refused::Untried(id.into()));
        }
        if !rehearsal.passed() {
            return Err(Refused::Failed(id.into()));
        }
        // An agreement to an older version ends with it.
        let steps = definition.steps.iter();
        let seals: BTreeSet<_> = steps.map(|step| definition.delivery_seal(step)).collect();
        kept.agreed.retain(|seal, _| seals.contains(seal));
        kept.state = State::On(Box::new(kept.latest.clone()));
        Ok(())
    }

    /// Replace the latest version of the scenario with this ID. The version
    /// that is on keeps running until the new one is tried and turned on.
    ///
    /// # Errors
    /// Fails if there is no such scenario.
    pub fn revise(&mut self, definition: Definition) -> Result<&Kept, Refused> {
        let kept = self.change(&definition.id.clone())?;
        if kept.latest.definition != definition {
            kept.latest.number += 1;
            kept.latest.definition = definition;
        }
        Ok(kept)
    }

    /// Turn a scenario off. It is not started again, and the others go on. A
    /// run that is under way ends as the core decides.
    ///
    /// # Errors
    /// Fails if there is no such scenario.
    pub fn retire(&mut self, id: &str) -> Result<(), Refused> {
        let kept = self.change(id)?;
        if matches!(kept.state, State::On(_)) {
            kept.state = State::Off;
        }
        Ok(())
    }

    /// Pin the version to run now. The core asks when its clock fires or when a
    /// person starts the scenario, and then runs the steps itself.
    ///
    /// # Errors
    /// Fails if the scenario is off, or names what has gone missing since it
    /// was turned on.
    pub fn begin(&self, id: &str, available: &Available) -> Result<Run, Refused> {
        let State::On(version) = &self.get(id)?.state else {
            return Err(Refused::Off(id.into()));
        };
        sound(&version.definition, available)?;
        Ok(Run(version.as_ref().clone()))
    }

    /// Whether an act of a run can go ahead. This answers from the product's
    /// own rules and from what a person agreed to, and adds no rule.
    ///
    /// # Errors
    /// Fails if the scenario, the step or the tool is not there.
    pub fn clear(
        &self,
        run: &Run,
        act: Act<'_>,
        available: &Available,
    ) -> Result<Clearance, Refused> {
        let definition = &run.0.definition;
        let kept = self.get(&definition.id)?;
        let step = definition.step(act.step).ok_or_else(|| Refused::NoStep {
            scenario: definition.id.clone(),
            step: act.step.into(),
        })?;
        let tool = available.tools.get(act.tool).ok_or_else(|| {
            let (part, name) = (Part::Tool, act.tool.into());
            Refused::Problems(vec![Problem::Missing { part, name }])
        })?;
        if !tool.asks {
            return Ok(Clearance::Open);
        }
        if let Some(delivery) = &step.delivery
            && tool.effect == Effect::Sends
            && step.uses.as_deref() == Some(act.tool)
            && kept.agreed.contains_key(&definition.delivery_seal(step))
        {
            return Ok(match delivery.outside(act) {
                None => Clearance::Agreed,
                Some(why) => Clearance::NeedsApproval(why),
            });
        }
        Ok(Clearance::NeedsApproval(Why::NotAgreed))
    }
}

impl Delivery {
    fn outside(&self, act: Act<'_>) -> Option<Why> {
        let within = |names: &[&str], agreed: &BTreeSet<String>| {
            !names.is_empty() && names.iter().all(|name| agreed.contains(*name))
        };
        if !within(act.to, &self.to) {
            return Some(Why::Recipient);
        }
        let same = match &self.content {
            Content::Exactly(text) => text == act.text,
            Content::From(steps) => within(act.from, steps),
        };
        (!same).then_some(Why::Content)
    }
}

fn sound(definition: &Definition, available: &Available) -> Result<(), Refused> {
    let problems = definition.problems(available);
    if problems.is_empty() {
        Ok(())
    } else {
        Err(Refused::Problems(problems))
    }
}
