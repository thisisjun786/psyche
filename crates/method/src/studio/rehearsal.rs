// SPDX-License-Identifier: AGPL-3.0-only
//! Trying a scenario. Nothing here can act: a [`Probe`] is asked to read or to
//! think, and every other step is written down instead.
use super::{Available, Content, Definition, Delivery, Effect, Step};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::pin::Pin;

/// One step that changes nothing. Only a dry run makes these.
#[derive(Debug)]
pub struct Look<'a> {
    step: &'a Step,
    inputs: BTreeMap<&'a str, &'a str>,
    withheld: Vec<&'a str>,
}

impl<'a> Look<'a> {
    #[must_use]
    pub fn task(&self) -> &'a str {
        &self.step.task
    }

    #[must_use]
    pub fn step(&self) -> &'a str {
        &self.step.id
    }

    /// A tool that the host listed as [`Effect::Reads`]. None means that the
    /// step only thinks.
    #[must_use]
    pub fn tool(&self) -> Option<&'a str> {
        self.step.uses.as_deref()
    }

    /// What the steps before it found.
    #[must_use]
    pub const fn inputs(&self) -> &BTreeMap<&'a str, &'a str> {
        &self.inputs
    }

    /// Steps before it that a dry run leaves out, so their results are missing.
    #[must_use]
    pub fn withheld(&self) -> &[&'a str] {
        &self.withheld
    }
}

/// What a probe found, or why it could not look.
pub type Looked<'a> = Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>>;

/// The reading half of a host. It is never handed a tool that writes, sends or
/// acts.
pub trait Probe: Send + Sync {
    fn look<'a>(&'a self, look: Look<'a>) -> Looked<'a>;
}

/// What a dry run showed. It belongs to one version of a scenario.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rehearsal {
    pub(super) seal: String,
    /// In the order they would run.
    pub steps: Vec<Tried>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tried {
    pub step: String,
    pub result: Trial,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trial {
    Found(String),
    Failed(String),
    /// A step before it failed.
    NotReached,
    /// It would have written, sent or acted, and did not.
    Withheld {
        tool: String,
        effect: Effect,
        delivery: Option<Delivery>,
        /// What it would have worked with.
        inputs: BTreeMap<String, String>,
    },
}

impl Rehearsal {
    /// Every step was tried or withheld.
    #[must_use]
    pub fn passed(&self) -> bool {
        !self
            .steps
            .iter()
            .any(|tried| matches!(tried.result, Trial::Failed(_) | Trial::NotReached))
    }
}

/// The definition has no problems here.
pub(super) async fn rehearse(
    definition: &Definition,
    available: &Available,
    probe: &dyn Probe,
) -> Rehearsal {
    let mut results: BTreeMap<&str, Trial> = BTreeMap::new();
    let order = definition.order();
    for step in &order {
        let mut inputs = BTreeMap::new();
        let mut withheld = Vec::new();
        let mut reached = true;
        // A delivery also carries results from further back.
        let content = match step.delivery.as_ref().map(|delivery| &delivery.content) {
            Some(Content::From(steps)) => Some(steps),
            _ => None,
        };
        for id in step.needs.iter().chain(content.into_iter().flatten()) {
            match results.get(id.as_str()) {
                Some(Trial::Found(text)) => {
                    inputs.insert(id.as_str(), text.as_str());
                }
                Some(Trial::Withheld { .. }) => withheld.push(id.as_str()),
                Some(Trial::Failed(_) | Trial::NotReached) | None => reached = false,
            }
        }
        let tool = step.uses.as_ref().and_then(|name| {
            let tool = available.tools.get(name)?;
            Some((name, tool.effect))
        });
        let result = match tool {
            _ if !reached => Trial::NotReached,
            Some((tool, effect)) if effect != Effect::Reads => Trial::Withheld {
                tool: tool.clone(),
                effect,
                delivery: step.delivery.clone(),
                inputs: inputs
                    .into_iter()
                    .map(|(id, text)| (id.into(), text.into()))
                    .collect(),
            },
            _ => {
                let look = Look {
                    step,
                    inputs,
                    withheld,
                };
                match probe.look(look).await {
                    Ok(text) => Trial::Found(text),
                    Err(why) => Trial::Failed(why),
                }
            }
        };
        results.insert(&step.id, result);
    }
    let steps = order
        .iter()
        .filter_map(|step| {
            Some(Tried {
                step: step.id.clone(),
                result: results.remove(step.id.as_str())?,
            })
        })
        .collect();
    Rehearsal {
        seal: definition.seal(),
        steps,
    }
}
