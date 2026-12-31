// SPDX-License-Identifier: AGPL-3.0-only
//! Reads what members and the comparison answer. Code looks up every quote, so whether a point
//! rests on evidence is never a model's own claim. A found quote proves that the words are
//! there, not that the claim follows from them.
use super::{Evidence, Matter, Reality};
use crate::{draw::draft::parse, life::ledger::AgentId};
use psys_outlets::{commit::Record, run::WorkerError};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// What a real room proposes to its core. It approves nothing and carries no permission.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Advice {
    pub answer: String,
    pub points: Vec<Point>,
    /// What the decision has to respect.
    pub conditions: Vec<Point>,
    /// Where the evidence does not settle who is right.
    pub disputes: Vec<Dispute>,
    pub unknowns: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Point {
    pub claim: String,
    pub evidence: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote: Option<String>,
    /// Whether the quote stands in evidence that it cites. Code decides.
    #[serde(default)]
    pub grounded: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dispute {
    pub about: String,
    pub positions: Vec<String>,
}

impl Advice {
    /// The advice in a record, if it is about real work. What a fictional space came to is no
    /// fact and no advice, so there is none to read from it.
    #[must_use]
    pub fn of(record: &Record) -> Option<Self> {
        let body: Value = serde_json::from_str(&record.proposal.body.0).ok()?;
        let real = body["reality"] == json!(Reality::Real);
        (real && record.proposal.kind == "space_advice")
            .then(|| serde_json::from_value(body).ok())
            .flatten()
    }

    /// Reads an answer to all of the evidence at once.
    pub(crate) fn read(matter: &Matter, raw: &str) -> Result<Self, WorkerError> {
        let mut advice: Self = parse(raw)?;
        said(&advice.answer)?;
        let all: Vec<_> = matter.evidence.iter().collect();
        ground(&mut advice.points, &all);
        ground(&mut advice.conditions, &all);
        Ok(advice)
    }
}

fn said(text: &str) -> Result<(), WorkerError> {
    if text.trim().is_empty() {
        return Err(WorkerError("an empty answer".into()));
    }
    Ok(())
}

/// Line breaks, spacing and case do not change a quote.
fn plain(text: &str) -> String {
    let words: Vec<_> = text.split_whitespace().collect();
    words.join(" ").to_lowercase()
}

fn ground(points: &mut [Point], seen: &[&Evidence]) {
    // One short word is found almost anywhere.
    const LEAST: usize = 8;
    for point in points {
        let quote = plain(point.quote.as_deref().unwrap_or_default());
        let whole = |e: &&&Evidence| plain(&e.text) == quote;
        let cited = seen.iter().filter(|e| point.evidence.contains(&e.id));
        let cited: Vec<_> = cited.collect();
        let known = point
            .evidence
            .iter()
            .all(|id| seen.iter().any(|e| e.id == *id));
        point.grounded = known
            && !quote.is_empty()
            && (quote.len() >= LEAST || cited.iter().any(whole))
            && cited.iter().any(|e| plain(&e.text).contains(&quote));
    }
}

pub(super) fn opinion(matter: &Matter, id: &str, raw: &str) -> Result<Value, WorkerError> {
    #[derive(Serialize, Deserialize)]
    struct Opinion {
        answer: String,
        points: Vec<Point>,
        conditions: Vec<Point>,
        unknowns: Vec<String>,
    }
    let mut opinion: Opinion = parse(raw)?;
    said(&opinion.answer)?;
    let seen: Vec<_> = matter.seen_by(id).collect();
    ground(&mut opinion.points, &seen);
    ground(&mut opinion.conditions, &seen);
    let mut body = json!(opinion);
    body["by"] = json!(id);
    Ok(body)
}

pub(super) fn advice(matter: &Matter, raw: &str) -> Result<Value, WorkerError> {
    let mut body = json!(Advice::read(matter, raw)?);
    body["question"] = json!(matter.question);
    body["by_when"] = json!(matter.by.map(|at| at.0));
    Ok(body)
}

pub(super) fn turn(matter: &Matter, id: &str, raw: &str) -> Result<Value, WorkerError> {
    #[derive(Deserialize)]
    struct Turn {
        say: String,
        evidence: Vec<String>,
        done: bool,
    }
    let mut turn: Turn = parse(raw)?;
    if !turn.done {
        said(&turn.say)?;
    }
    turn.evidence
        .retain(|cited| matter.seen_by(id).any(|e| e.id == *cited));
    Ok(json!({"by":id,"say":turn.say,"evidence":turn.evidence,"done":turn.done}))
}

pub(super) fn draft(id: &str, raw: &str) -> Result<Value, WorkerError> {
    #[derive(Deserialize)]
    struct Draft {
        draft: String,
    }
    let Draft { draft } = parse(raw)?;
    said(&draft)?;
    Ok(json!({"by":id,"draft":draft}))
}

/// Notes on one's own draft or on nobody's are left out.
pub(super) fn critique(members: &[AgentId], id: &str, raw: &str) -> Result<Value, WorkerError> {
    #[derive(Deserialize)]
    struct Note {
        of: String,
        points: Vec<String>,
    }
    #[derive(Deserialize)]
    struct Notes {
        notes: Vec<Note>,
    }
    let Notes { notes } = parse(raw)?;
    let other = |note: &Note| note.of != id && members.contains(&note.of);
    Ok(notes
        .into_iter()
        .filter(other)
        .map(|note| json!({"by":id,"of":note.of,"points":note.points}))
        .collect())
}

pub(super) fn revision(id: &str, raw: &str) -> Result<Value, WorkerError> {
    #[derive(Deserialize)]
    struct Revision {
        draft: String,
        changed: Vec<String>,
    }
    let Revision { draft, changed } = parse(raw)?;
    said(&draft)?;
    Ok(json!({"by":id,"draft":draft,"changed":changed}))
}

/// Takes every quote out and leaves whether it was found.
pub(super) fn unquoted(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            fields.remove("quote");
            fields.values_mut().for_each(unquoted);
        }
        Value::Array(items) => items.iter_mut().for_each(unquoted),
        _ => {}
    }
}

#[cfg(test)]
mod tests;
