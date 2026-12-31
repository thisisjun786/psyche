// SPDX-License-Identifier: AGPL-3.0-only
//! Decode one Messages answer. Only message_stop commits the ordered blocks.

use psys_outlets::usage::Observations;
use psys_types::{Block, Format, Json, ModelError, Piece, Stop};
use serde::Deserialize;
use serde_json::{Value, value::RawValue};

#[cfg(test)]
mod tests;

pub(crate) struct Anthropic {
    model: String,
    started: bool,
    closed: bool,
    observations: Observations,
    pub(super) thinking_tokens: Option<u64>,
    actual_model: Option<String>,
    account: Option<String>,
    open: Option<Open>,
    blocks: Vec<Block>,
    calls: usize,
    reason: Option<Stop>,
}

enum Open {
    Text(String),
    Call {
        id: String,
        tool: String,
        initial: String,
        fragments: Option<String>,
    },
    Thinking(Value),
    Redacted(String),
}

#[derive(Deserialize)]
struct Event<'a> {
    #[serde(rename = "type")]
    kind: String,
    index: Option<usize>,
    #[serde(borrow)]
    content_block: Option<&'a RawValue>,
    message: Option<Value>,
    delta: Option<Value>,
    usage: Option<Value>,
}

fn field<'a>(object: &'a Value, name: &str) -> Option<&'a str> {
    object.get(name)?.as_str()
}

impl Anthropic {
    pub(crate) fn new(model: String) -> Self {
        Self {
            model,
            started: false,
            closed: false,
            observations: Observations::new(Format::Messages),
            thinking_tokens: None,
            actual_model: None,
            account: None,
            open: None,
            blocks: Vec::new(),
            calls: 0,
            reason: None,
        }
    }

    fn usage(&mut self, data: &Value) -> Option<Piece> {
        if !data.is_null() {
            data.as_object()?;
            // Observations ignores malformed counts, but the stream must reject them.
            for key in [
                "input_tokens",
                "cache_creation_input_tokens",
                "cache_read_input_tokens",
                "output_tokens",
            ] {
                if !data[key].is_null() && !data[key].is_u64() {
                    return None;
                }
            }
            self.observations.observe(data);
            self.thinking_tokens = data["output_tokens_details"]["thinking_tokens"]
                .as_u64()
                .or(self.thinking_tokens);
            if let Some(account) = field(data, "account") {
                self.account = Some(account.into());
            }
        }
        Some(Piece::Usage(
            self.observations
                .usage(self.actual_model.clone(), self.account.clone()),
        ))
    }

    pub(crate) fn event(&mut self, raw: &str) -> Result<Vec<Piece>, ModelError> {
        if !self.closed
            && raw.trim_start().starts_with('{')
            && let Ok(event) = serde_json::from_str(raw)
            && let Some(pieces) = self.accept(event)
        {
            return Ok(pieces);
        }
        self.closed = true;
        if self.calls > super::MAX_CALLS {
            return Err(super::failure::later());
        }
        Err(super::failure::malformed())
    }

    fn accept(&mut self, event: Event<'_>) -> Option<Vec<Piece>> {
        let mut pieces = Vec::new();
        let index = Some(self.blocks.len());
        match event.kind.as_str() {
            "ping" => {}
            "message_start" if !self.started => {
                let message = event.message?;
                message.as_object()?;
                self.started = true;
                self.actual_model = field(&message, "model").map(String::from);
                self.account = field(&message, "account").map(String::from);
                pieces.push(self.usage(&message["usage"])?);
            }
            _ if !self.started => return None,
            "message_stop" if self.open.is_none() => {
                let reason = self.reason.take()?;
                self.closed = true;
                let calls = self.blocks.iter().any(|b| matches!(b, Block::Call { .. }));
                if reason == Stop::Calls && !calls {
                    return None;
                }
                if matches!(reason, Stop::CutOff | Stop::Refused) {
                    self.blocks.retain(|b| !matches!(b, Block::Call { .. }));
                } else if calls {
                    if reason != Stop::Calls {
                        return None;
                    }
                    for block in &self.blocks {
                        if let Block::Call { args, .. } = block {
                            super::validate_arguments(&args.0).ok()?;
                        }
                    }
                }
                pieces.extend(self.blocks.drain(..).map(Piece::Block));
                pieces.push(Piece::End(reason));
            }
            _ if self.reason.is_some() => return None,
            "message_delta" if self.open.is_none() => {
                let delta = event.delta?;
                delta.as_object()?;
                self.reason = match delta.get("stop_reason") {
                    None | Some(Value::Null) => None,
                    Some(reason) => Some(match reason.as_str()? {
                        "end_turn" | "stop_sequence" => Stop::Done,
                        "tool_use" => Stop::Calls,
                        "max_tokens" | "model_context_window_exceeded" | "pause_turn" => {
                            Stop::CutOff
                        }
                        "refusal" => Stop::Refused,
                        _ => return None,
                    }),
                };
                if let Some(data) = event.usage {
                    pieces.push(self.usage(&data)?);
                }
            }
            "content_block_start" if event.index == index && self.open.is_none() => {
                let raw = event.content_block?.get();
                let block: Value = serde_json::from_str(raw).ok()?;
                self.open = Some(match field(&block, "type")? {
                    "text" => {
                        let text = field(&block, "text")?;
                        if !text.is_empty() {
                            pieces.push(Piece::Text(text.into()));
                        }
                        Open::Text(text.into())
                    }
                    "tool_use" => {
                        // Messages streams calls before the stop reason, so bound them
                        // as they arrive. Responses can inspect the entire output first.
                        self.calls += 1;
                        if self.calls > super::MAX_CALLS {
                            return None;
                        }
                        #[derive(Deserialize)]
                        struct Tool<'a> {
                            id: String,
                            name: String,
                            #[serde(borrow)]
                            input: &'a RawValue,
                        }
                        let Tool { id, name, input } = serde_json::from_str(raw).ok()?;
                        if id.trim().is_empty()
                            || name.trim().is_empty()
                            || !block["input"].is_object()
                            || self
                                .blocks
                                .iter()
                                .any(|b| matches!(b, Block::Call { id: seen, .. } if seen == &id))
                        {
                            return None;
                        }
                        Open::Call {
                            id,
                            tool: name,
                            initial: input.get().into(),
                            fragments: None,
                        }
                    }
                    "thinking" => {
                        field(&block, "thinking")?;
                        Open::Thinking(block)
                    }
                    "redacted_thinking" => {
                        field(&block, "data")?;
                        Open::Redacted(raw.into())
                    }
                    _ => return None,
                });
            }
            "content_block_delta" if event.index == index => {
                let delta = event.delta?;
                match (self.open.as_mut()?, field(&delta, "type")?) {
                    (Open::Text(text), "text_delta") => {
                        let fragment = field(&delta, "text")?;
                        text.push_str(fragment);
                        pieces.push(Piece::Text(fragment.into()));
                    }
                    (Open::Call { fragments, .. }, "input_json_delta") => {
                        fragments
                            .get_or_insert_default()
                            .push_str(field(&delta, "partial_json")?);
                    }
                    (Open::Thinking(block), kind @ ("thinking_delta" | "signature_delta")) => {
                        let key = if kind == "thinking_delta" {
                            "thinking"
                        } else {
                            "signature"
                        };
                        if block.get(key).is_none() {
                            block[key] = Value::String(String::new());
                        }
                        let Value::String(text) = &mut block[key] else {
                            return None;
                        };
                        text.push_str(field(&delta, key)?);
                    }
                    _ => return None,
                }
            }
            "content_block_stop" if event.index == index => {
                self.blocks.push(match self.open.take()? {
                    Open::Text(text) => Block::Text(text),
                    Open::Call {
                        id,
                        tool,
                        initial,
                        fragments,
                    } => {
                        // A call without arguments can stream only empty fragments.
                        let fragments = fragments.filter(|text| !text.trim().is_empty());
                        if fragments.is_some()
                            && !serde_json::from_str::<Value>(&initial)
                                .ok()?
                                .as_object()?
                                .is_empty()
                        {
                            return None;
                        }
                        let args = fragments.unwrap_or(initial);
                        Block::Call {
                            item_id: None,
                            id,
                            tool,
                            args: Json(args),
                        }
                    }
                    Open::Thinking(block) => {
                        if field(&block, "signature")?.is_empty() {
                            return None;
                        }
                        Block::Opaque {
                            model: self.model.clone(),
                            provider: Format::Messages.name().into(),
                            raw: Json(block.to_string()),
                        }
                    }
                    Open::Redacted(raw) => Block::Opaque {
                        model: self.model.clone(),
                        provider: Format::Messages.name().into(),
                        raw: Json(raw),
                    },
                });
            }
            _ => return None,
        }
        Some(pieces)
    }
}
