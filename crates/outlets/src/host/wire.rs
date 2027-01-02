// SPDX-License-Identifier: AGPL-3.0-only
use serde::de::{Deserializer, Error, MapAccess, Visitor};
use serde_json::{Map, Value};
use std::fmt;
use std::sync::LazyLock;

pub(super) static SPEC: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(include_str!("v1.json")).expect("host contract"));

#[derive(Clone, Copy)]
pub enum Direction {
    Request,
    Event,
}

/// Includes the final LF.
pub fn max_request_bytes() -> u64 {
    SPEC["maxRequestBytes"].as_u64().unwrap()
}

pub(super) fn token(s: &str) -> bool {
    !s.is_empty() && !s.chars().any(|c| c.is_whitespace() || c.is_control())
}

// Parsing straight into Value would silently replace an earlier run token.
struct RequestFields;

impl<'de> Visitor<'de> for RequestFields {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a request with distinct fields")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut input: A) -> Result<Value, A::Error> {
        let mut fields = Map::new();
        while let Some((key, value)) = input.next_entry()? {
            if fields.insert(key, value).is_some() {
                return Err(A::Error::custom("duplicate request field"));
            }
        }
        Ok(Value::Object(fields))
    }
}

pub(super) fn request(line: &[u8]) -> Option<Value> {
    let body = line.strip_suffix(b"\n")?;
    if line.len() as u64 > max_request_bytes() || body.contains(&b'\n') {
        return None;
    }
    let mut reader = serde_json::Deserializer::from_slice(body);
    let frame = (&mut reader).deserialize_map(RequestFields).ok()?;
    reader.end().ok()?;
    Some(frame)
}

fn matches(rule: &Value, value: &Value) -> bool {
    if let Some(choices) = rule.as_array() {
        return choices.contains(value);
    }
    let rule = rule.as_str().unwrap();
    if value.is_null() {
        return rule.ends_with('?');
    }
    match rule.trim_end_matches('?') {
        "id" | "uint" => value
            .as_u64()
            .is_some_and(|n| (n > 0 || rule != "id") && n <= SPEC["maxInteger"].as_u64().unwrap()),
        "bool" => value.is_boolean(),
        "string" => value.is_string(),
        "strings" => value
            .as_array()
            .is_some_and(|items| items.iter().all(Value::is_string)),
        "nonblank" => value.as_str().is_some_and(|s| !s.trim().is_empty()),
        "token" => value.as_str().is_some_and(token),
        _ => false,
    }
}

/// Classify a parsed JSON frame using the same table as non-Rust hosts.
/// Treat an incompatible greeting or an unknown request as a refusal.
pub fn decode(direction: Direction, frame: &Value) -> &str {
    let shapes = match direction {
        Direction::Request => &SPEC["request"],
        Direction::Event => &SPEC["event"],
    };
    let Some(shape) = frame["type"].as_str().and_then(|name| shapes.get(name)) else {
        return "invalid";
    };
    let fields = shape["fields"].as_object().unwrap();
    // A core can say more in an event than the table asks for. A request is exact.
    let more = frame.as_object().unwrap().len() != fields.len() + 1;
    if (more && matches!(direction, Direction::Request))
        || !fields
            .iter()
            .all(|(name, rule)| frame.get(name).is_some_and(|v| matches(rule, v)))
    {
        return "invalid";
    }
    if frame["type"] == "ready" && frame["version"] != SPEC["version"] {
        return "incompatible";
    }
    if let Some(meaning) = shape["nullRun"].as_str()
        && frame["run"].is_null()
    {
        return meaning;
    }
    match shape["meaning"].as_str().unwrap() {
        "$when" => frame["when"].as_str().unwrap(),
        meaning => meaning,
    }
}
