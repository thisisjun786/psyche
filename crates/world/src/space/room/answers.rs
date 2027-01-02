// SPDX-License-Identifier: AGPL-3.0-only
//! Reads what members and the comparison answer. Code looks up every quote, so whether a point
//! rests on evidence is never a model's own claim. A found quote proves that the words are
//! there, not that the claim follows from them.
use super::{Evidence, Matter, Reality};
use crate::{draw::draft::parse, life::ledger::AgentId};
use psys_outlets::{commit::Record, run::WorkerError};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;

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
    /// How many independent originals stand behind the reasons of everyone who was asked. Three
    /// who read the same document count once. Code counts, and only quotes it found.
    #[serde(default)]
    pub originals: usize,
}

/// What a room comes to that only supposes. It is a proposal with its open questions, and it
/// says so wherever it goes. Nothing turns it into [`Advice`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Supposition {
    /// Always [`Reality::Hypothetical`].
    reality: Reality,
    pub proposal: String,
    pub points: Vec<Point>,
    pub conditions: Vec<Point>,
    pub disputes: Vec<Dispute>,
    /// What would have to be known first.
    pub questions: Vec<String>,
    pub originals: usize,
}

impl Supposition {
    #[must_use]
    pub fn reality(&self) -> Reality {
        self.reality
    }

    /// The proposal in a record of a space that supposes, and `None` for any other.
    #[must_use]
    pub fn of(record: &Record) -> Option<Self> {
        Self::read(record, &serde_json::from_str(&record.proposal.body.0).ok()?)
    }

    pub(super) fn read(record: &Record, body: &Value) -> Option<Self> {
        let advice = came_to(record, body, Reality::Hypothetical)?;
        Some(Self {
            reality: Reality::Hypothetical,
            proposal: advice.answer,
            points: advice.points,
            conditions: advice.conditions,
            disputes: advice.disputes,
            questions: advice.unknowns,
            originals: advice.originals,
        })
    }
}

/// What a room of this reality came to, if the record says so.
fn came_to(record: &Record, body: &Value, reality: Reality) -> Option<Advice> {
    let same = body["reality"] == json!(reality) && record.proposal.kind == "space_advice";
    same.then(|| serde_json::from_value(body.clone()).ok())
        .flatten()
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
    /// fact and no advice, and what was only supposed is a [`Supposition`].
    #[must_use]
    pub fn of(record: &Record) -> Option<Self> {
        let body = serde_json::from_str(&record.proposal.body.0).ok()?;
        came_to(record, &body, Reality::Real)
    }

    /// Reads an answer to all of the evidence at once.
    pub(crate) fn read(matter: &Matter, raw: &str) -> Result<Self, WorkerError> {
        let mut advice: Self = parse(raw)?;
        said(&advice.answer)?;
        let all: Vec<_> = matter.evidence.iter().collect();
        ground(&mut advice.points, &all);
        ground(&mut advice.conditions, &all);
        advice.originals = independent(matter, &rests_on(matter, advice.reasons()));
        Ok(advice)
    }

    fn reasons(&self) -> impl Iterator<Item = &Point> {
        self.points.iter().chain(&self.conditions)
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

/// The evidence in which the grounded quotes of these points really stand.
fn rests_on<'a>(matter: &Matter, points: impl IntoIterator<Item = &'a Point>) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    for point in points.into_iter().filter(|point| point.grounded) {
        let quote = plain(point.quote.as_deref().unwrap_or_default());
        let cited = matter
            .evidence
            .iter()
            .filter(|e| point.evidence.contains(&e.id));
        let cited = cited.filter(|e| plain(&e.text).contains(&quote));
        found.extend(cited.map(|e| e.id.clone()));
    }
    found
}

fn independent(matter: &Matter, evidence: &BTreeSet<String>) -> usize {
    let originals = matter.originals();
    let first = evidence.iter().filter_map(|id| originals.get(id.as_str()));
    first.collect::<BTreeSet<_>>().len()
}

/// The evidence behind the reasons that the members gave in their opinions.
pub(super) fn behind<'a>(
    matter: &Matter,
    opinions: impl Iterator<Item = &'a Value>,
) -> BTreeSet<String> {
    let all = opinions.flat_map(|body| body["opinions"].as_array().into_iter().flatten());
    let reasons = all.flat_map(|one| [&one["points"], &one["conditions"]]);
    let points: Vec<Point> = reasons
        .filter_map(Value::as_array)
        .flatten()
        .filter_map(|point| Point::deserialize(point).ok())
        .collect();
    rests_on(matter, &points)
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

/// `behind` is what the members' own reasons rested on.
pub(super) fn advice(
    matter: &Matter,
    behind: &BTreeSet<String>,
    raw: &str,
) -> Result<Value, WorkerError> {
    let mut advice = Advice::read(matter, raw)?;
    let mut evidence = rests_on(matter, advice.reasons());
    evidence.extend(behind.iter().cloned());
    advice.originals = independent(matter, &evidence);
    let mut body = json!(advice);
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
        #[serde(default)]
        settles: Vec<String>,
        #[serde(default)]
        opens: Vec<String>,
        #[serde(default)]
        closes: Vec<String>,
    }
    let mut turn: Turn = parse(raw)?;
    if !turn.done {
        said(&turn.say)?;
    }
    turn.evidence
        .retain(|cited| matter.seen_by(id).any(|e| e.id == *cited));
    let mut body = json!({"by":id,"say":turn.say,"evidence":turn.evidence,"done":turn.done});
    for (name, marks) in [
        ("settles", turn.settles),
        ("opens", turn.opens),
        ("closes", turn.closes),
    ] {
        if !marks.is_empty() {
            body[name] = json!(marks);
        }
    }
    Ok(body)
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
