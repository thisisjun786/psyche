// SPDX-License-Identifier: AGPL-3.0-only
//! One step of a method and the outputs it hands on. Themis reads and checks
//! them, a core passes them on and Daedalus decides what may start.
use super::Criterion;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Step {
    pub id: String,
    /// What the worker is asked to do.
    pub task: String,
    /// Steps whose evidence has to be there first.
    #[serde(default)]
    pub needs: Vec<String>,
    /// What it hands on.
    #[serde(default)]
    pub gives: Vec<Slot>,
    #[serde(default)]
    pub criteria: Vec<Criterion>,
    /// The card of a design map that this step works on.
    #[serde(default)]
    pub card: Option<String>,
    /// The method says that it may be left out.
    #[serde(default)]
    pub optional: bool,
    /// The methods it is done by, by name. The core gives their pages to whoever
    /// does the step.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
    /// It acts outside, so losing its result means finding out before a repeat.
    #[serde(default)]
    pub outward: bool,
}

impl Step {
    #[must_use]
    pub fn new(id: &str, task: &str) -> Self {
        Self {
            id: id.into(),
            task: task.into(),
            needs: Vec::new(),
            gives: Vec::new(),
            criteria: Vec::new(),
            card: None,
            optional: false,
            skills: Vec::new(),
            outward: false,
        }
    }

    #[must_use]
    pub fn needs(mut self, steps: &[&str]) -> Self {
        self.needs.extend(steps.iter().map(|id| (*id).into()));
        self
    }

    #[must_use]
    pub fn gives(mut self, slot: Slot) -> Self {
        self.gives.push(slot);
        self
    }

    /// Add a `done_when` line, read with [`Criterion::read`].
    #[must_use]
    pub fn done_when(mut self, line: &str) -> Self {
        self.criteria.push(Criterion::read(line));
        self
    }

    #[must_use]
    pub fn card(mut self, id: &str) -> Self {
        self.card = Some(id.into());
        self
    }

    #[must_use]
    pub const fn optional(mut self) -> Self {
        self.optional = true;
        self
    }

    #[must_use]
    pub const fn outward(mut self) -> Self {
        self.outward = true;
        self
    }
}

/// What the goal takes from a design map: a card's ID and its `done_when`
/// lines. The map stays the only place that says what state the card is in.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Card {
    pub id: String,
    pub done_when: Vec<String>,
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
