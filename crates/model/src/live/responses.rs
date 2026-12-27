// SPDX-License-Identifier: MIT

use crate::usage::Observations;
use psyche_types::{Block, Format, Json, ModelError, Piece, Stop, Usage};
use serde::Deserialize;
use serde_json::{Value, value::RawValue};
use std::collections::BTreeSet;

#[cfg(test)]
mod tests;

pub(crate) struct Responses {
    model: String,
    pub(super) usage: Usage,
    pub(super) prompt: Option<u64>,
}

#[derive(Deserialize)]
struct Event<'a> {
    #[serde(rename = "type")]
    kind: String,
    #[serde(borrow)]
    delta: Option<&'a RawValue>,
    #[serde(borrow)]
    response: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct Response<'a> {
    status: Option<String>,
    #[serde(default)]
    incomplete_details: Value,
    error: Option<Value>,
    model: Option<String>,
    account: Option<String>,
    #[serde(default)]
    usage: Value,
    #[serde(borrow)]
    output: Option<Vec<&'a RawValue>>,
}

fn malformed() -> ModelError {
    ModelError::Fatal("Malformed Responses event".into())
}

fn string(value: &Value) -> Result<String, ModelError> {
    value.as_str().map(str::to_owned).ok_or_else(malformed)
}

fn call(item: &Value, calls: &mut BTreeSet<String>) -> Result<Block, ModelError> {
    let args = item["arguments"]
        .as_str()
        .ok_or_else(super::failure::later)?;
    super::validate_arguments(args)?;
    let id = string(&item["call_id"])?;
    let tool = string(&item["name"])?;
    if id.trim().is_empty() || tool.trim().is_empty() || !calls.insert(id.clone()) {
        return Err(malformed());
    }
    Ok(Block::Call {
        item_id: match &item["id"] {
            Value::Null => None,
            value => Some(string(value)?),
        },
        id,
        tool,
        args: Json(args.to_owned()),
    })
}

impl Responses {
    pub(crate) fn new(model: String) -> Self {
        Self {
            model,
            usage: Usage::default(),
            prompt: None,
        }
    }

    pub(crate) fn event(&mut self, raw: &str) -> Result<Vec<Piece>, ModelError> {
        let event: Event = serde_json::from_str(raw).map_err(|_| malformed())?;
        match event.kind.as_str() {
            "response.output_text.delta" | "response.refusal.delta" => {
                let delta = event.delta.ok_or_else(malformed)?;
                let text = serde_json::from_str(delta.get()).map_err(|_| malformed())?;
                Ok(vec![Piece::Text(text)])
            }
            "response.completed" | "response.incomplete" => {
                let response = event.response.ok_or_else(malformed)?;
                self.finish(
                    serde_json::from_str(response.get()).map_err(|_| malformed())?,
                    event.kind == "response.incomplete",
                )
            }
            _ => Ok(Vec::new()),
        }
    }

    fn finish(
        &mut self,
        response: Response<'_>,
        incomplete: bool,
    ) -> Result<Vec<Piece>, ModelError> {
        let mut observations = Observations::new(Format::Responses);
        observations.observe(&response.usage);
        self.prompt = response.usage["input_tokens"].as_u64();
        // A completed response can report usage even when its calls are invalid.
        self.usage = observations.usage(response.model, response.account);
        let counts = Piece::Usage(self.usage.clone());
        if incomplete || response.status.as_deref() == Some("incomplete") {
            let stop = if response.incomplete_details["reason"] == "content_filter" {
                Stop::Refused
            } else {
                Stop::CutOff
            };
            return Ok(vec![counts, Piece::End(stop)]);
        }
        if response.error.is_some()
            || !matches!(response.status.as_deref(), None | Some("completed"))
        {
            return Err(malformed());
        }

        // A later refusal or cutoff invalidates every call in this answer.
        let mut items = Vec::new();
        let mut refused = false;
        let mut call_count = 0;
        for raw in response.output.ok_or_else(malformed)? {
            let item: Value = serde_json::from_str(raw.get()).map_err(|_| malformed())?;
            match item.get("status") {
                Some(status) if status == "incomplete" => {
                    return Ok(vec![counts, Piece::End(Stop::CutOff)]);
                }
                Some(status) if status == "completed" => {}
                None => {}
                _ => return Err(malformed()),
            }
            if item["type"] == "function_call" {
                call_count += 1;
            }
            if item["type"] == "message" {
                for part in item["content"].as_array().ok_or_else(malformed)? {
                    match part["type"].as_str() {
                        Some("output_text") if !part["text"].is_string() => return Err(malformed()),
                        Some("refusal") => {
                            part["refusal"].as_str().ok_or_else(malformed)?;
                            refused = true;
                        }
                        _ => {}
                    }
                }
            }
            items.push((raw, item));
        }
        if !refused && call_count > super::MAX_CALLS {
            return Err(super::failure::later());
        }

        let mut pieces = Vec::new();
        let mut calls = BTreeSet::new();
        let mut stop = if refused { Stop::Refused } else { Stop::Done };
        for (raw, item) in items {
            match item["type"].as_str().ok_or_else(malformed)? {
                "reasoning" | "message" => pieces.push(Piece::Block(Block::Opaque {
                    provider: Format::Responses.name().into(),
                    model: self.model.clone(),
                    raw: Json(raw.get().to_owned()),
                })),
                "function_call" if !refused => {
                    pieces.push(Piece::Block(call(&item, &mut calls)?));
                    stop = Stop::Calls;
                }
                _ => {}
            }
        }
        pieces.extend([counts, Piece::End(stop)]);
        Ok(pieces)
    }
}
