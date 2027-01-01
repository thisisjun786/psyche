// SPDX-License-Identifier: AGPL-3.0-only
//! What a piece of work is given before it starts, and how the core proves that it
//! is done. Daedalus runs the steps and Themis brings the methods. They meet only in
//! these shapes, and the core joins the two.
use crate::BoxFuture;
use std::{collections::BTreeSet, fmt};

/// What can prove a criterion. One kind never stands in for another.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Proof {
    /// A test that ran and passed.
    Test,
    /// A file with the promised content.
    File,
    /// A receipt from outside, such as that of a delivery.
    Receipt,
}

/// One thing that has to be true at the end, named before the work starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Criterion {
    /// Unique within its envelope.
    pub id: String,
    pub text: String,
    pub proof: Proof,
}

/// The goal, its limits, the places for evidence and when to stop. Nothing private
/// belongs here, because every worker below reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Envelope {
    pub goal: String,
    /// The names of what the work may touch, as the core defines them. They are
    /// compared as they are: no name contains another.
    pub scope: BTreeSet<String>,
    /// Whether the work may change anything. Reading needs no permission.
    pub writes: bool,
    pub criteria: Vec<Criterion>,
    /// When to stop and report instead of going on.
    pub stop: Vec<String>,
}

/// Why a part of the work cannot have this envelope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Wider {
    /// It would change something, and the whole may only read.
    Writes,
    /// This name is outside the scope of the whole.
    Scope(String),
}

impl fmt::Display for Wider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Writes => f.write_str("the whole work only reads"),
            Self::Scope(name) => write!(f, "{name} is outside the scope of the whole work"),
        }
    }
}

impl std::error::Error for Wider {}

impl Envelope {
    /// The envelope for a part of this work. It also stops where the whole does.
    ///
    /// # Errors
    /// Refuses a part that could do more than the whole.
    pub fn part(&self, mut part: Self) -> Result<Self, Wider> {
        if part.writes && !self.writes {
            return Err(Wider::Writes);
        }
        if let Some(name) = part.scope.difference(&self.scope).next() {
            return Err(Wider::Scope(name.clone()));
        }
        for stop in &self.stop {
            if !part.stop.contains(stop) {
                part.stop.push(stop.clone());
            }
        }
        Ok(part)
    }
}

/// The core's word that it checked a result. What it names, only the core can open.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct EvidenceRef {
    /// The [`Criterion::id`] that it proves.
    pub criterion: String,
    pub proof: Proof,
    /// Where the core keeps what it saw.
    pub reference: String,
}

/// What a check found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Checked {
    Proven(EvidenceRef),
    /// The check ran, and the criterion does not hold. The reason goes back to the
    /// step that caused it.
    Missing(String),
    /// Nobody can tell now. This is neither progress nor failure, so look again
    /// before anything is repeated.
    Unknown(String),
}

/// The core's side. It looks for itself: a worker's report only says where.
pub trait EvidenceChecker: Send + Sync {
    /// `claim` is where the worker says the evidence is, such as a path, the name of
    /// a test run or the ID of a delivery.
    fn check<'a>(&'a self, criterion: &'a Criterion, claim: &'a str) -> BoxFuture<'a, Checked>;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn envelope(scope: &[&str], writes: bool, stop: &[&str]) -> Envelope {
        Envelope {
            goal: "Publish the tide table".into(),
            scope: scope.iter().map(|name| (*name).to_owned()).collect(),
            writes,
            criteria: Vec::new(),
            stop: stop.iter().map(|when| (*when).to_owned()).collect(),
        }
    }

    #[test]
    fn a_part_never_does_more_than_the_whole() {
        let whole = envelope(&["charts", "notes"], true, &["the harbour closes"]);
        let part = whole.part(envelope(&["charts"], true, &["no data"]));
        assert_eq!(part.unwrap().stop, ["no data", "the harbour closes"]);
        let outside = whole.part(envelope(&["charts", "mail"], false, &[]));
        assert_eq!(outside, Err(Wider::Scope("mail".into())));

        let reading = envelope(&["charts"], false, &[]);
        assert_eq!(
            reading.part(envelope(&["charts"], true, &[])),
            Err(Wider::Writes)
        );
        assert!(reading.part(envelope(&["charts"], false, &[])).is_ok());
    }
}
