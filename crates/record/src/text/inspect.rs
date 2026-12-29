// SPDX-License-Identifier: AGPL-3.0-only
//! Inspect JSON without reserializing signed bytes or collapsing duplicate keys.
use serde_json::{Value, value::RawValue};

// Counts encodings inside strings, never structural array or object depth.
const LAYERS: usize = 8;

pub(super) struct Inspect<'a> {
    pub(super) hidden: &'a [String],
    pub(super) exact: &'a [String],
}

impl<'a> Inspect<'a> {
    pub(super) fn new(hidden: &'a [String]) -> Self {
        Self { hidden, exact: &[] }
    }

    pub(super) fn clear(&self, text: &str) -> bool {
        self.hidden.is_empty() || super::configured(text, self.hidden, None) == text
    }

    pub(super) fn value(&self, text: &str) -> bool {
        !self.exact.iter().any(|v| v.trim() == text.trim()) && self.clear(text)
    }

    fn field(&self, text: &str, remaining: usize) -> bool {
        // A JSON string may hold arbitrary prose. Inspect its escape spans
        // even when the decoded text is not itself a complete JSON document.
        if !self.value(text) {
            return false;
        }
        if remaining == LAYERS || !text.trim_start().starts_with(['{', '[', '"']) {
            return true;
        }
        if serde_json::from_str::<&RawValue>(text).is_err() {
            return true;
        }
        remaining > 0 && self.strings(text, remaining - 1)
    }

    // RawValue checks the whole grammar iteratively. Walk the quoted spans
    // in order, including names, decoding only those that contain escapes.
    fn strings(&self, text: &str, remaining: usize) -> bool {
        if serde_json::from_str::<&RawValue>(text).is_err() {
            return false;
        }
        let mut bytes = text.bytes().enumerate();
        while let Some((start, _)) = bytes.find(|&(_, b)| b == b'"') {
            let mut escaped = false;
            loop {
                match bytes.next() {
                    Some((_, b'\\')) => {
                        escaped = true;
                        if bytes.next().is_none() {
                            return false;
                        }
                    }
                    Some((end, b'"')) => {
                        let decoded;
                        let value = if escaped {
                            let Ok(s) = serde_json::from_str::<String>(&text[start..=end]) else {
                                return false;
                            };
                            decoded = s;
                            &decoded[..]
                        } else {
                            &text[start + 1..end]
                        };
                        // Short inferred values can coincide with schema keys.
                        // Configured secrets still apply to every byte and key.
                        if !self.exact.is_empty() && text[end + 1..].trim_start().starts_with(':') {
                            if !self.clear(value) {
                                return false;
                            }
                        } else if !self.field(value, remaining) {
                            return false;
                        }
                        break;
                    }
                    Some((_, 0..=31)) | None => return false,
                    _ => {}
                }
            }
        }
        true
    }

    pub(super) fn json(&self, text: &str) -> bool {
        self.clear(text) && self.strings(text, LAYERS - 1)
    }

    pub(super) fn copied_entry(&self, text: &str) -> bool {
        self.strings(text, LAYERS)
    }

    // Only the record's own fixed-shape envelope has already been encoded.
    // Provider bytes and argument JSON are still strings at this point.
    pub(super) fn entry(&self, value: &Value) -> bool {
        match value {
            Value::String(text) => self.clear(text),
            Value::Array(items) => items.iter().all(|item| self.entry(item)),
            Value::Object(map) => map.iter().all(|(name, field)| {
                self.clear(name)
                    && match (name.as_str(), field) {
                        ("raw", Value::String(raw)) => self.json(raw),
                        ("args", Value::String(args))
                            if map.get("kind").and_then(Value::as_str) == Some("call") =>
                        {
                            self.json(args)
                        }
                        _ => self.entry(field),
                    }
            }),
            Value::Null | Value::Bool(_) | Value::Number(_) => true,
        }
    }
}
