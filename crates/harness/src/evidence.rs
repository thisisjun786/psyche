// SPDX-License-Identifier: AGPL-3.0-only
//! What a step owes, what came back and how it ended. The host fills in what it
//! saw itself. What a worker says about its own work is kept and proves nothing.
use crate::Step;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// How a line is proved. One kind never stands in for another.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Proof {
    /// A test that ran.
    Test,
    /// Another check by machine.
    Check,
    /// A file that is there and is not empty.
    File,
    /// What the receiver of an outward act confirmed.
    Receipt,
    /// Someone other than the maker looked at it.
    Judgment,
}

#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub struct Criterion {
    /// The whole line, with its ending.
    pub text: String,
    pub proof: Proof,
}

impl Criterion {
    /// Read a `done_when` line. Its ending says how it is proved: `(test)`,
    /// `(check)`, `(file)` or `(receipt)`. Any other line needs a judgment.
    #[must_use]
    pub fn read(line: &str) -> Self {
        let line = line.trim();
        let proof = [
            ("(test)", Proof::Test),
            ("(check)", Proof::Check),
            ("(file)", Proof::File),
            ("(receipt)", Proof::Receipt),
        ]
        .into_iter()
        .find(|(ending, _)| line.ends_with(ending))
        .map_or(Proof::Judgment, |(_, proof)| proof);
        Self {
            text: line.into(),
            proof,
        }
    }

    #[must_use]
    pub fn met(&self, source: &str) -> Finding {
        self.found(Verdict::Met, source)
    }

    #[must_use]
    pub fn found(&self, verdict: Verdict, source: &str) -> Finding {
        Finding {
            criterion: self.clone(),
            verdict,
            source: source.into(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Met,
    NotMet,
    /// It could not be checked here. This is no failure of the work.
    Undecided,
}

/// What the host saw about one line.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Finding {
    pub criterion: Criterion,
    pub verdict: Verdict,
    /// The run, digest or receipt behind it. Without one a met line counts as unproved.
    pub source: String,
}

/// An output that a step hands on, and the form it has to have.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Slot {
    pub name: String,
    /// Fields that must be filled in, in a JSON object or in each object of a
    /// list. Without any the output only has to be there and not be empty.
    #[serde(default)]
    pub fields: Vec<String>,
}

/// One output as it was found. The next step gets its name and digest.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Handed {
    pub name: String,
    pub digest: String,
    /// What its form lacks. This says nothing about whether the content is right.
    pub gaps: Vec<String>,
}

impl Slot {
    #[must_use]
    pub fn file(name: &str) -> Self {
        Self {
            name: name.into(),
            fields: Vec::new(),
        }
    }

    #[must_use]
    pub fn form(name: &str, fields: &[&str]) -> Self {
        Self {
            name: name.into(),
            fields: fields.iter().map(|field| (*field).into()).collect(),
        }
    }

    /// Check the bytes that the host read itself.
    #[must_use]
    pub fn inspect(&self, bytes: &[u8]) -> Handed {
        Handed {
            name: self.name.clone(),
            digest: digest(bytes),
            gaps: self.gaps(bytes),
        }
    }

    fn gaps(&self, bytes: &[u8]) -> Vec<String> {
        use serde_json::Value;
        if bytes.is_empty() {
            return vec!["it is empty".into()];
        }
        if self.fields.is_empty() {
            return Vec::new();
        }
        let blank = |row: &Value, field: &str| match row.get(field) {
            None | Some(Value::Null) => true,
            Some(Value::String(text)) => text.trim().is_empty(),
            Some(Value::Array(list)) => list.is_empty(),
            Some(Value::Object(map)) => map.is_empty(),
            Some(Value::Bool(_) | Value::Number(_)) => false,
        };
        match serde_json::from_slice::<Value>(bytes) {
            Ok(one @ Value::Object(_)) => self
                .fields
                .iter()
                .filter(|field| blank(&one, field))
                .cloned()
                .collect(),
            Ok(Value::Array(rows)) if !rows.is_empty() && rows.iter().all(Value::is_object) => self
                .fields
                .iter()
                .filter_map(|field| {
                    let at = rows.iter().position(|row| blank(row, field))?;
                    Some(format!("{field} in row {}", at + 1))
                })
                .collect(),
            _ => vec!["it is no JSON object or list of objects".into()],
        }
    }
}

/// The name of exact bytes: SHA-256 in lower-case hex.
#[must_use]
pub fn digest(bytes: &[u8]) -> String {
    base16ct::lower::encode_string(&Sha256::digest(bytes))
}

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
