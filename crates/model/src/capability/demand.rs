// SPDX-License-Identifier: AGPL-3.0-only
//! Read from an encoded request which options it uses. The bytes decide, so a
//! request that was encoded elsewhere passes the same check.
use psys_outlets::capability::{Capability, Lane};
use psys_types::Format;
use serde::Deserialize;
use serde_json::{Value, value::RawValue};
use std::collections::BTreeMap;

const UNKNOWN: Capability = Capability::Unknown(Lane::Text);

/// Settings of the encoder that select no option.
const PLAIN: [&str; 14] = [
    "model",
    "stream",
    "max_tokens",
    "max_output_tokens",
    "metadata",
    "cache_control",
    "store",
    "include",
    "prompt_cache_key",
    "instructions",
    "system",
    // Read below.
    "messages",
    "input",
    "tools",
];

type Fields<'a> = BTreeMap<String, &'a RawValue>;

fn fields(raw: &RawValue) -> Option<Fields<'_>> {
    serde_json::from_str(raw.get()).ok()
}

fn value(raw: &RawValue) -> Value {
    serde_json::from_str(raw.get()).unwrap_or_default()
}

/// The model and options of a request. Anything unfamiliar becomes
/// [`Capability::Unknown`], which no record verifies.
pub(crate) fn demands(format: Format, bytes: &[u8]) -> (String, Vec<Capability>) {
    read(format, bytes).unwrap_or_else(|| (String::new(), vec![UNKNOWN]))
}

fn read(format: Format, bytes: &[u8]) -> Option<(String, Vec<Capability>)> {
    let body: Fields = serde_json::from_slice(bytes).ok()?;
    let model = value(body.get("model")?).as_str()?.to_owned();
    let mut options = Vec::new();
    for (name, raw) in &body {
        match (name.as_str(), format) {
            ("thinking", Format::Messages) => {
                let setting = value(raw);
                let count = setting.as_object()?.len();
                options.push(
                    match (setting["type"].as_str(), budget(&setting["budget_tokens"])) {
                        (Some("disabled"), None) if count == 1 => Capability::ThinkingOff,
                        (Some("enabled"), Some(tokens)) if count == 2 => {
                            Capability::ThinkingBudget(tokens)
                        }
                        _ => UNKNOWN,
                    },
                );
            }
            ("reasoning", Format::Responses) => {
                let setting = value(raw);
                let count = setting.as_object()?.len();
                options.push(
                    match (setting["effort"].as_str(), budget(&setting["max_tokens"])) {
                        (Some("none"), None) if count == 1 => Capability::ThinkingOff,
                        (Some(level), None) if count == 1 => Capability::Effort(level.into()),
                        (None, Some(tokens)) if count == 1 => Capability::ThinkingBudget(tokens),
                        _ => UNKNOWN,
                    },
                );
            }
            ("output_config", Format::Messages) => {
                for (name, raw) in fields(raw)? {
                    options.push(match (name.as_str(), value(raw).as_str()) {
                        ("effort", Some(level)) => Capability::Effort(level.into()),
                        ("format", _) => Capability::Schema,
                        _ => UNKNOWN,
                    });
                }
            }
            ("text", Format::Responses) => {
                let only_format = fields(raw)?.keys().all(|name| name == "format");
                options.push(if only_format {
                    Capability::Schema
                } else {
                    UNKNOWN
                });
            }
            ("tools", _) => {
                let tools: Vec<&RawValue> = serde_json::from_str(raw.get()).ok()?;
                if !tools.is_empty() {
                    options.push(Capability::Tools);
                }
            }
            ("messages" | "input", _) => {
                options.extend(files(raw)?);
            }
            ("thinking", _) => options.push(UNKNOWN),
            (name, _) if PLAIN.contains(&name) => {}
            _ => options.push(UNKNOWN),
        }
    }
    Some((model, options))
}

fn budget(tokens: &Value) -> Option<u32> {
    tokens.as_u64()?.try_into().ok()
}

/// What the files of a conversation ask for. No record proves a document or a
/// recording yet, so those stay unknown.
fn files(messages: &RawValue) -> Option<Vec<Capability>> {
    #[derive(Deserialize)]
    struct Message<'a> {
        #[serde(borrow)]
        content: Option<&'a RawValue>,
    }
    #[derive(Deserialize)]
    struct Part<'a> {
        #[serde(rename = "type", default)]
        kind: String,
        #[serde(borrow)]
        content: Option<&'a RawValue>,
    }
    fn read(content: &RawValue, found: &mut Vec<Capability>) -> Option<()> {
        // A plain string has no parts.
        if !content.get().starts_with('[') {
            return Some(());
        }
        let parts: Vec<Part> = serde_json::from_str(content.get()).ok()?;
        for part in parts {
            let asks = match part.kind.as_str() {
                "image" | "input_image" => Some(Capability::Vision),
                "document" | "input_file" | "input_audio" => Some(UNKNOWN),
                _ => None,
            };
            found.extend(asks.filter(|one| !found.contains(one)));
            // A tool result can hold parts of its own.
            if let Some(content) = part.content {
                read(content, found)?;
            }
        }
        Some(())
    }
    let messages: Vec<Message> = serde_json::from_str(messages.get()).ok()?;
    let mut found = Vec::new();
    for content in messages.iter().filter_map(|message| message.content) {
        read(content, &mut found)?;
    }
    Some(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capability::suite;
    use psys_outlets::{
        capability::Trial,
        wire::{Dialect, encode},
    };

    fn asked(format: Format, body: &str) -> Vec<Capability> {
        demands(format, body.as_bytes()).1
    }

    #[test]
    fn every_trial_asks_for_exactly_the_option_it_tests() {
        for option in suite::standard(Lane::Text)
            .into_iter()
            .chain([Capability::ThinkingBudget(2048)])
        {
            let Some(Trial::Text(request)) = suite::trial(&option, "m") else {
                panic!("no text trial");
            };
            for (format, dialect) in [
                (Format::Messages, Dialect::Direct),
                (Format::Responses, Dialect::Chat("route")),
            ] {
                let wire = encode(&request, format, "same", None, dialect).unwrap();
                let (model, options) = demands(format, &wire.bytes);
                assert_eq!(model, "m");
                if option == Capability::Answer {
                    assert_eq!(options, []);
                } else {
                    assert_eq!(options, std::slice::from_ref(&option));
                }
            }
        }
    }

    #[test]
    fn unfamiliar_settings_are_never_overlooked() {
        for body in [
            "not json",
            r#"{"messages":[]}"#,
            r#"{"model":"m","temperature":1}"#,
            r#"{"model":"m","reasoning":{"effort":"high"}}"#,
            r#"{"model":"m","thinking":{"type":"adaptive"}}"#,
            r#"{"model":"m","thinking":{"type":"enabled","budget_tokens":2048,"display":"omitted"}}"#,
            r#"{"model":"m","output_config":{"speed":"fast"}}"#,
        ] {
            assert_eq!(asked(Format::Messages, body), [UNKNOWN], "{body}");
        }
        for body in [
            r#"{"model":"m","reasoning":{"effort":"high","summary":"auto"}}"#,
            r#"{"model":"m","thinking":{"type":"disabled"}}"#,
            r#"{"model":"m","text":{"verbosity":"low"}}"#,
        ] {
            assert_eq!(asked(Format::Responses, body), [UNKNOWN], "{body}");
        }
        let nested = r#"{"model":"m","messages":[{"content":[{"type":"tool_result","content":[{"type":"image"}]}]}]}"#;
        assert_eq!(asked(Format::Messages, nested), [Capability::Vision]);
    }

    #[test]
    fn a_document_or_recording_is_more_than_a_record_proves() {
        let both = r#"{"model":"m","messages":[{"role":"user","content":[{"type":"image"},{"type":"document"},{"type":"image"}]}]}"#;
        let asks = asked(Format::Messages, both);
        assert_eq!(asks, [Capability::Vision, UNKNOWN]);
        let sound = r#"{"model":"m","input":[{"role":"user","content":[{"type":"input_audio"}]}]}"#;
        assert_eq!(asked(Format::Responses, sound), [UNKNOWN]);
    }
}
