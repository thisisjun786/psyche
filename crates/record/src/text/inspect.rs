// SPDX-License-Identifier: MIT
//! Inspect JSON without reserializing signed bytes or collapsing duplicate keys.
use serde_json::{Value, value::RawValue};

// Counts encodings inside strings, never structural array or object depth.
const LAYERS: usize = 8;

// Free text includes labels such as "[tool stopped]" and "{example}".
// A quoted string, a container with JSON tokens, or a truncated opener
// must survive a complete parse. Typed JSON never needs this distinction.
fn looks_like_json(text: &str) -> bool {
    let text = text.trim_start();
    if text.starts_with('"') {
        return true;
    }
    let Some(rest) = text.strip_prefix(['[', '{']) else {
        return false;
    };
    let rest = rest.trim_start();
    rest.is_empty()
        || rest.starts_with(['[', '{', ']', '}', '-'])
        || rest.starts_with(|c: char| c.is_ascii_digit())
        || rest.contains(['"', '\\', ':'])
        || ["null", "true", "false"]
            .iter()
            .any(|word| rest.starts_with(word))
}

pub(super) struct Inspect<'a>(pub(super) &'a [String]);

impl Inspect<'_> {
    fn clear(&self, text: &str) -> bool {
        self.0.is_empty() || super::configured(text, self.0, None) == text
    }

    fn field(&self, text: &str, remaining: usize) -> bool {
        self.clear(text)
            && (!looks_like_json(text) || (remaining > 0 && self.strings(text, remaining - 1)))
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
                        if !self.field(value, remaining) {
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

    pub(super) fn readable_output(&self, text: &str) -> bool {
        self.field(text, LAYERS)
    }

    pub(super) fn copied_entry(&self, text: &str) -> bool {
        self.strings(text, LAYERS)
    }

    // Only the record's own fixed-shape envelope has already been encoded.
    // Provider bytes and argument JSON are still strings at this point.
    pub(super) fn entry(&self, value: &Value) -> bool {
        match value {
            Value::String(text) => self.field(text, LAYERS),
            Value::Array(items) => items.iter().all(|item| self.entry(item)),
            Value::Object(map) => map.iter().all(|(name, field)| {
                self.field(name, LAYERS)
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
