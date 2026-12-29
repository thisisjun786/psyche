// SPDX-License-Identifier: AGPL-3.0-only
//! The journal form of `Arrival`, on the envelope of a words entry.
use crate::{Session, codec::BAD};
use psyche_outlets::store::{Arrival, StoreError};
use psyche_types::{Entry, Item};
use serde_json::Value;

/// Prefix of the note that binds an unfinished run to an engine.
pub const REQUIRES: &str = "requires ";

/// The engine that such a note names.
pub fn required_engine(note: &str) -> Option<&str> {
    note.strip_prefix(REQUIRES)
        .filter(|name| psyche_outlets::outlets::is_engine_name(name))
}

const REQUIRED: &str = "world_required";
const EXCHANGE: &str = "world_exchange";

fn flag(line: &Value, name: &str) -> Result<Option<bool>, StoreError> {
    line.get(name)
        .map(|value| value.as_bool().ok_or(BAD))
        .transpose()
}

pub(crate) fn encode(arrival: Arrival, line: &mut Value) {
    if let Some(required) = arrival.world_required {
        line[REQUIRED] = required.into();
    }
    if arrival.world_exchange {
        line[EXCHANGE] = true.into();
    }
}

pub(crate) fn decode(line: &Value) -> Result<Arrival, StoreError> {
    Ok(Arrival {
        world_required: flag(line, REQUIRED)?,
        world_exchange: flag(line, EXCHANGE)?.unwrap_or_default(),
    })
}

impl<S> Session<S> {
    /// Record this beside all words accepted from now on.
    pub fn with_arrival(mut self, arrival: Arrival) -> Self {
        self.arrival = arrival;
        self
    }

    /// What was recorded beside these words. `None` for any other entry.
    pub fn arrival(&self, item: &Item) -> Result<Option<Arrival>, StoreError> {
        if !matches!(item.event, Entry::Words(_)) {
            return Ok(None);
        }
        let damaged = StoreError::Damaged { seq: item.seq };
        (item.seq as usize)
            .checked_sub(1)
            .and_then(|index| self.lines.get(index))
            .and_then(|line| serde_json::from_str(&line.0).ok())
            .and_then(|line| decode(&line).ok())
            .map(Some)
            .ok_or(damaged)
    }
}
