// SPDX-License-Identifier: MIT
use super::super::{
    MAX_CALLS,
    failure::{later, malformed},
    validate_arguments,
};
use psyche_types::{Block, Json, ModelError, Piece, Stop};
use serde_json::Value;
use std::collections::BTreeSet;

#[derive(Default)]
struct Call {
    id: String,
    tool: String,
    arguments: String,
}

fn check_arguments(mut raw: &str, secret: &str) -> Result<(), ModelError> {
    validate_arguments(raw)?;
    if raw.contains(secret) {
        return Err(malformed());
    }
    // Tools see decoded strings. Inspect every key and value, including
    // duplicate fields that deserializing into a map would discard.
    if raw.contains('\\') {
        while let Some(start) = raw.find('"') {
            raw = &raw[start..];
            let mut strings = serde_json::Deserializer::from_str(raw).into_iter::<String>();
            let decoded = strings
                .next()
                .ok_or_else(malformed)?
                .map_err(|_| malformed())?;
            if decoded.contains(secret) {
                return Err(malformed());
            }
            raw = &raw[strings.byte_offset()..];
        }
    }
    Ok(())
}

/// A finish reason can precede a separate usage chunk. Only [DONE] releases
/// calls, after checking the entire batch and any trailing error.
#[derive(Default)]
pub(in crate::live) struct Chat {
    calls: Vec<Call>,
    reasoning: String,
    stop: Option<Stop>,
    refused: bool,
    text: String,
    sent: usize,
}

impl Chat {
    pub(in crate::live) fn event(
        &mut self,
        event: &Value,
        secret: &str,
    ) -> Result<Vec<Piece>, ModelError> {
        let choices = event["choices"].as_array().ok_or_else(malformed)?;
        if choices.is_empty() && event["usage"].is_object() {
            return Ok(vec![]);
        }
        let [choice] = choices.as_slice() else {
            return Err(malformed());
        };
        if self.stop.is_some() || choice["index"] != 0 {
            return Err(malformed());
        }
        let delta = &choice["delta"];
        if !delta.is_object() || !delta["function_call"].is_null() {
            return Err(malformed());
        }
        if !delta["reasoning_content"].is_null() {
            self.reasoning
                .push_str(delta["reasoning_content"].as_str().ok_or_else(malformed)?);
        }
        self.refused |= !delta["refusal"].is_null();
        if !delta["tool_calls"].is_null() {
            for part in delta["tool_calls"].as_array().ok_or_else(malformed)? {
                self.fragment(part)?;
            }
        }
        if !choice["finish_reason"].is_null() {
            self.stop = Some(match choice["finish_reason"].as_str() {
                _ if self.refused => Stop::Refused,
                Some("stop") if self.calls.is_empty() => Stop::Done,
                Some("tool_calls") if !self.calls.is_empty() => Stop::Calls,
                Some("length") => Stop::CutOff,
                Some("content_filter") => Stop::Refused,
                _ => return Err(later()),
            });
        }
        if delta["content"].is_null() {
            return Ok(vec![]);
        }
        self.text
            .push_str(delta["content"].as_str().ok_or_else(malformed)?);
        // A provider must not be able to echo the credential across deltas.
        let pending = &self.text[self.sent..];
        if pending.contains(secret) {
            return Err(malformed());
        }
        let hold = (1..secret.len().min(pending.len() + 1))
            .rev()
            .find(|&n| pending.as_bytes().ends_with(&secret.as_bytes()[..n]))
            .unwrap_or_default();
        let end = self.text.len() - hold;
        let piece = &self.text[self.sent..end];
        self.sent = end;
        Ok(if piece.is_empty() {
            vec![]
        } else {
            vec![Piece::Text(piece.into())]
        })
    }

    fn fragment(&mut self, part: &Value) -> Result<(), ModelError> {
        let index = part["index"].as_u64().ok_or_else(malformed)?;
        if index >= MAX_CALLS as u64 || index > self.calls.len() as u64 {
            return Err(later());
        }
        if index == self.calls.len() as u64 {
            self.calls.push(Call::default());
        }
        let call = &mut self.calls[index as usize];
        if !part["type"].is_null() && part["type"] != "function" {
            return Err(malformed());
        }
        let function = &part["function"];
        for (value, target) in [
            (&part["id"], &mut call.id),
            (&function["name"], &mut call.tool),
        ] {
            if !value.is_null() {
                if !target.is_empty() {
                    return Err(malformed());
                }
                *target = value.as_str().ok_or_else(malformed)?.into();
            }
        }
        if !function["arguments"].is_null() {
            call.arguments
                .push_str(function["arguments"].as_str().ok_or_else(malformed)?);
        }
        Ok(())
    }

    pub(in crate::live) fn finish(
        &mut self,
        secret: &str,
        attempt: &super::SendGuard<'_>,
    ) -> Result<Vec<Piece>, ModelError> {
        let stop = self.stop.take().ok_or_else(later)?;
        let mut pieces = Vec::new();
        if self.sent < self.text.len() {
            pieces.push(Piece::Text(self.text[self.sent..].into()));
        }
        if !self.text.is_empty() {
            pieces.push(Piece::Block(Block::Text(std::mem::take(&mut self.text))));
        }
        // Some thinking models require this field on the assistant turn
        // preceding tool results. Keep it out of visible text and previews.
        if !self.reasoning.is_empty() && matches!(stop, Stop::Done | Stop::Calls) {
            if self.reasoning.contains(secret) {
                return Err(malformed());
            }
            let billing = attempt.billing.as_ref().ok_or_else(malformed)?;
            let raw =
                serde_json::json!({"type":"riya_reasoning", "reasoning_content":self.reasoning});
            pieces.push(Piece::Block(Block::Opaque {
                provider: billing.route.provider.clone(),
                model: attempt.model.clone(),
                raw: Json(raw.to_string()),
            }));
        }
        if stop == Stop::Calls {
            let mut ids = BTreeSet::new();
            for call in self.calls.drain(..) {
                if call.id.trim().is_empty()
                    || call.tool.trim().is_empty()
                    || !ids.insert(call.id.clone())
                    || call.tool.contains(secret)
                    || call.id.contains(secret)
                {
                    return Err(malformed());
                }
                check_arguments(&call.arguments, secret)?;
                pieces.push(Piece::Block(Block::Call {
                    id: call.id,
                    item_id: None,
                    tool: call.tool,
                    args: Json(call.arguments),
                }));
            }
        }
        pieces.push(Piece::End(stop));
        Ok(pieces)
    }
}
