// SPDX-License-Identifier: AGPL-3.0-only
//! Between the types of the port and the columns.
use psys_corpus::{Fault, sha256};
use psys_outlets::{
    Owner,
    corpus::{Original, Reaction, Target},
    outlets::SourceRef,
};
use psys_types::Json;
use serde_json::Value;

/// PostgreSQL takes every character but one.
pub fn clean(text: &str) -> String {
    text.replace('\0', "\u{fffd}")
}

// A number that does not fit is kept as the bits it has, as the ledger does.
pub fn bits(number: u64) -> i64 {
    i64::from_be_bytes(number.to_be_bytes())
}

pub fn number(bits: i64) -> u64 {
    u64::from_be_bytes(bits.to_be_bytes())
}

pub fn scope(owner: &Owner) -> [u8; 32] {
    let parts = [owner.product(), owner.person(), owner.agent()];
    let mut bytes = Vec::new();
    for part in parts {
        bytes.extend((part.len() as u64).to_be_bytes());
        bytes.extend(part.as_bytes());
    }
    sha256(&bytes)
}

pub fn body(body: &Json) -> Result<Value, Fault> {
    let bad = |_| Fault::Refused("the facts of a step are no JSON".into());
    let mut value = serde_json::from_str(&body.0).map_err(bad)?;
    scrub(&mut value);
    Ok(value)
}

fn scrub(value: &mut Value) {
    match value {
        Value::String(text) if text.contains('\0') => *text = clean(text),
        Value::Array(list) => list.iter_mut().for_each(scrub),
        Value::Object(map) => {
            map.values_mut().for_each(scrub);
            if map.keys().any(|key| key.contains('\0')) {
                *map = std::mem::take(map)
                    .into_iter()
                    .map(|(key, value)| (clean(&key), value))
                    .collect();
            }
        }
        _ => {}
    }
}

type Columns = (&'static str, String, i64, Option<[u8; 32]>);

pub fn target(target: &Target) -> Columns {
    match target {
        Target::Original(store, source) => {
            let id = clean(&source.id);
            (store.name(), id, bits(source.revision), None)
        }
        Target::Text(text) => {
            let hash = sha256(text.as_bytes());
            let hex = hash.iter().map(|byte| format!("{byte:02x}")).collect();
            ("blob", hex, 0, Some(hash))
        }
    }
}

/// `None` for a store that only a newer version knows.
pub fn read_target(
    store: &str,
    id: String,
    revision: i64,
    content: Option<Vec<u8>>,
) -> Option<Target> {
    if let Some(content) = content {
        return String::from_utf8(content).ok().map(Target::Text);
    }
    let revision = number(revision);
    Some(Target::Original(
        Original::parse(store)?,
        SourceRef { id, revision },
    ))
}

pub fn rating(reaction: &Reaction) -> (Option<bool>, Option<&str>) {
    match reaction {
        Reaction::Feedback { good, reason } => (Some(*good), reason.as_deref()),
        _ => (None, None),
    }
}

pub fn read_reaction(kind: &str, good: Option<bool>, reason: Option<String>) -> Option<Reaction> {
    Some(match (kind, good) {
        ("accepted", _) => Reaction::Accepted,
        ("rejected", _) => Reaction::Rejected,
        ("corrected", _) => Reaction::Corrected,
        ("ignored", _) => Reaction::Ignored,
        ("verified", _) => Reaction::Verified,
        ("feedback", Some(good)) => Reaction::Feedback { good, reason },
        _ => return None,
    })
}
