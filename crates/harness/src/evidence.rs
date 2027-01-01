// SPDX-License-Identifier: AGPL-3.0-only
//! What a step owes, what came back and how it ended. The host fills in what it
//! saw itself. What a worker says about its own work is kept and proves nothing.
use psys_outlets::envelope::{Criterion, Finding, Handed, Proof, Step, Verdict};
use serde::{Deserialize, Serialize};

/// Everything one step tells when it ends.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Reports {
    pub handed: Vec<Handed>,
    pub findings: Vec<Finding>,
    /// The worker's own words. They are shown and never count as evidence.
    #[serde(default)]
    pub said: Option<String>,
}

/// How the worker stopped working, as the host saw it.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ending {
    /// It says that it finished.
    Done,
    /// It failed. Nothing outward is left open.
    Failed,
    /// It was stopped and has ended. Nothing outward is left open.
    Stopped,
    /// Nobody knows whether an outward act happened.
    Unknown,
}

/// How a step ended, judged by its evidence.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Outcome {
    Done,
    Skipped(Why),
    Failed(Vec<Fault>),
    Stopped,
    /// It is checked before anything runs again.
    Unknown,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Why {
    /// Somebody decided so and said why.
    Reason(String),
    /// It was reported as finished and left nothing behind.
    NoEvidence,
}

/// One thing that keeps a step from being done.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub enum Fault {
    #[error("the worker failed")]
    Worker,
    #[error("{0} was not handed over")]
    NotHanded(String),
    #[error("{name}: {gap}")]
    Gap { name: String, gap: String },
    #[error("no evidence: {0}")]
    Unproved(String),
    #[error("not met: {0}")]
    NotMet(String),
    #[error("could not be checked: {0}")]
    Undecided(String),
}

impl Fault {
    /// Whether the form is wrong. Otherwise it is the content, or the worker.
    #[must_use]
    pub const fn is_form(&self) -> bool {
        matches!(self, Self::NotHanded(_) | Self::Gap { .. })
    }
}

impl Reports {
    fn verdict(&self, criterion: &Criterion) -> Option<Verdict> {
        let mut found = self
            .findings
            .iter()
            .filter(|finding| finding.criterion == *criterion)
            .filter(|finding| finding.verdict != Verdict::Met || !finding.source.trim().is_empty())
            .map(|finding| finding.verdict);
        let first = found.next()?;
        // One failed look outweighs any number of good ones.
        Some(found.fold(first, |worst, next| match (worst, next) {
            (Verdict::NotMet, _) | (_, Verdict::NotMet) => Verdict::NotMet,
            (Verdict::Undecided, _) | (_, Verdict::Undecided) => Verdict::Undecided,
            (Verdict::Met, Verdict::Met) => Verdict::Met,
        }))
    }

    /// Whether this proves the line.
    #[must_use]
    pub fn proves(&self, criterion: &Criterion) -> bool {
        self.verdict(criterion) == Some(Verdict::Met)
    }

    fn faults(&self, step: &Step) -> Vec<Fault> {
        let mut faults = Vec::new();
        for slot in &step.gives {
            match self.handed.iter().find(|handed| handed.name == slot.name) {
                None => faults.push(Fault::NotHanded(slot.name.clone())),
                Some(handed) => faults.extend(handed.gaps.iter().map(|gap| Fault::Gap {
                    name: slot.name.clone(),
                    gap: gap.clone(),
                })),
            }
        }
        for criterion in &step.criteria {
            let text = criterion.text.clone();
            match self.verdict(criterion) {
                Some(Verdict::Met) => {}
                Some(Verdict::NotMet) => faults.push(Fault::NotMet(text)),
                Some(Verdict::Undecided) => faults.push(Fault::Undecided(text)),
                None => faults.push(Fault::Unproved(text)),
            }
        }
        faults
    }

    /// The only place that decides what an ending is worth.
    pub(crate) fn outcome(&self, step: &Step, ending: Ending) -> Outcome {
        let faults = self.faults(step);
        match ending {
            Ending::Unknown => Outcome::Unknown,
            Ending::Stopped if !self.went_out(step) => Outcome::Stopped,
            Ending::Failed => {
                let empty = self.handed.is_empty() && self.findings.is_empty();
                let seen = faults.into_iter().filter(|_| !empty);
                Outcome::Failed([Fault::Worker].into_iter().chain(seen).collect())
            }
            // "Sent" without a receipt is no more than a claim.
            _ if step.outward && !self.settled(step) => Outcome::Unknown,
            _ if faults.is_empty() => Outcome::Done,
            _ if self.nothing(step) => Outcome::Skipped(Why::NoEvidence),
            _ => Outcome::Failed(faults),
        }
    }

    /// Whether every receipt that the step owes says yes or no.
    fn settled(&self, step: &Step) -> bool {
        step.criteria
            .iter()
            .filter(|criterion| criterion.proof == Proof::Receipt)
            .all(|criterion| {
                matches!(
                    self.verdict(criterion),
                    Some(Verdict::Met | Verdict::NotMet)
                )
            })
    }

    /// Whether a receipt shows that the act happened.
    pub(crate) fn went_out(&self, step: &Step) -> bool {
        step.outward
            && step
                .criteria
                .iter()
                .any(|criterion| criterion.proof == Proof::Receipt && self.proves(criterion))
    }

    fn nothing(&self, step: &Step) -> bool {
        step.gives
            .iter()
            .all(|slot| self.handed.iter().all(|handed| handed.name != slot.name))
            && step
                .criteria
                .iter()
                .all(|criterion| self.verdict(criterion).is_none())
    }
}
