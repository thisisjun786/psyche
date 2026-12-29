// SPDX-License-Identifier: AGPL-3.0-only

use psyche_outlets::usage::Observations;
use psyche_types::{Block, CHATGPT_STATE, Format, Json, ModelError, Piece, Stop, Usage};
use serde::Deserialize;
use serde_json::{Value, value::RawValue};
use std::collections::BTreeSet;

#[cfg(test)]
mod tests;

pub(crate) struct Responses {
    model: String,
    pub(super) usage: Usage,
    pub(super) prompt: Option<u64>,
    pub(super) thinking_tokens: Option<u64>,
    pub(super) retry_reason: Option<&'static str>,
    subscription: Option<Subscription>,
}

/// A ChatGPT account's stream. Its last event may omit the output that
/// earlier events completed.
struct Subscription {
    label: String,
    tag: String,
    items: Vec<Box<RawValue>>,
    size: usize,
}

#[derive(Deserialize)]
struct Event<'a> {
    #[serde(rename = "type")]
    kind: String,
    #[serde(borrow)]
    delta: Option<&'a RawValue>,
    #[serde(borrow)]
    response: Option<&'a RawValue>,
    #[serde(borrow)]
    item: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct Response<'a> {
    status: Option<Value>,
    incomplete_details: Option<Value>,
    finish_reason: Option<Value>,
    stop_reason: Option<Value>,
    error: Option<Value>,
    model: Option<String>,
    account: Option<String>,
    #[serde(default)]
    usage: Value,
    #[serde(borrow)]
    output: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct Item {
    #[serde(rename = "type")]
    kind: String,
    status: Option<String>,
}

#[derive(Deserialize)]
struct Message {
    role: Option<String>,
    content: Value,
    refusal: Option<Value>,
}

#[derive(Deserialize)]
struct Call<'a> {
    id: Option<String>,
    call_id: Option<String>,
    name: Option<String>,
    #[serde(borrow)]
    arguments: Option<&'a RawValue>,
}

const EVENT: &str = "Responses event is malformed.";
const DELTA: &str = "Responses text delta is missing or invalid.";
const BODY: &str = "Responses terminal body is missing or malformed.";
const STATUS: &str = "Responses did not report successful completion.";
const REASON: &str = "Responses returned an invalid stop reason.";
const ERROR: &str = "Responses returned an error with the answer.";
const OUTPUT: &str = "Responses output is missing or is not an array.";
const ITEM: &str = "Responses output item is malformed.";
const ITEM_STATUS: &str = "Responses output item has an invalid status.";
const CONTENT: &str = "Responses message content is missing or invalid.";
const TEXT: &str = "Responses output text is missing or invalid.";
const REFUSAL: &str = "Responses refusal is missing or invalid.";
const CALL_FIELDS: &str = "Responses function call has invalid or repeated fields.";
const CALL_ID: &str = "Responses function call has no usable ID.";
const DUPLICATE: &str = "Responses repeated a function call ID.";
const NAME: &str = "Responses function call has no usable name.";
const ARGUMENTS: &str = "Responses function arguments must be a complete JSON object.";
const MISSING_CALL: &str = "Responses reported tool use without a final function call.";

/// Only known, fixed diagnostics may enter a journal. Other model adapters
/// can supply arbitrary strings in the same error variant.
pub fn responses_diagnostic(error: &ModelError) -> Option<&'static str> {
    let ModelError::MalformedStream(reason) = error else {
        return None;
    };
    recorded_diagnostic(reason)
}

/// Recheck the allowlist before displaying a diagnostic from an older journal.
pub fn recorded_diagnostic(reason: &str) -> Option<&'static str> {
    [
        EVENT,
        DELTA,
        BODY,
        STATUS,
        REASON,
        ERROR,
        OUTPUT,
        ITEM,
        ITEM_STATUS,
        CONTENT,
        TEXT,
        REFUSAL,
        CALL_FIELDS,
        CALL_ID,
        DUPLICATE,
        NAME,
        ARGUMENTS,
        MISSING_CALL,
    ]
    .into_iter()
    .find(|&message| message == reason)
}

fn invalid(reason: &'static str) -> ModelError {
    ModelError::MalformedStream(reason)
}

fn arguments_json(raw: &RawValue) -> Option<String> {
    // Preserve number literals, escaping and key order in object arguments.
    let args = if raw.get().starts_with('{') {
        raw.get().to_owned()
    } else {
        serde_json::from_str::<String>(raw.get()).ok()?
    };
    super::validate_arguments(&args).ok()?;
    Some(args)
}

fn empty(output: &str) -> bool {
    output == "null"
        || output
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
            .is_some_and(|rest| rest.trim().is_empty())
}

impl Responses {
    pub(crate) fn new(model: String) -> Self {
        Self {
            model,
            usage: Usage::default(),
            prompt: None,
            thinking_tokens: None,
            retry_reason: None,
            subscription: None,
        }
    }

    pub(super) fn subscription(model: String, label: String, tag: String) -> Self {
        Self {
            subscription: Some(Subscription {
                label,
                tag,
                items: Vec::new(),
                size: 0,
            }),
            ..Self::new(model)
        }
    }

    fn retry(&mut self, reason: &'static str) -> ModelError {
        self.retry_reason = Some(reason);
        super::failure::later()
    }

    fn call(raw: &RawValue, calls: &mut BTreeSet<String>) -> Result<Block, ModelError> {
        let Call {
            mut id,
            call_id,
            name,
            arguments,
        } = serde_json::from_str(raw.get()).map_err(|_| invalid(CALL_FIELDS))?;
        // A translated call can carry just one identifier. Use it once, as
        // the correlation ID, without inventing a separate replay item ID.
        let call_id = call_id
            .or_else(|| id.take())
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| invalid(CALL_ID))?;
        let tool = name
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| invalid(NAME))?;
        if !calls.insert(call_id.clone()) {
            return Err(invalid(DUPLICATE));
        }
        let args = arguments
            .and_then(arguments_json)
            .ok_or_else(|| invalid(ARGUMENTS))?;
        Ok(Block::Call {
            item_id: id.filter(|s| !s.trim().is_empty()),
            id: call_id,
            tool,
            args: Json(args),
        })
    }

    pub(crate) fn event(&mut self, raw: &str) -> Result<Vec<Piece>, ModelError> {
        if !raw.trim_start().starts_with('{') {
            return Err(invalid(EVENT));
        }
        let event: Event = serde_json::from_str(raw).map_err(|_| invalid(EVENT))?;
        match event.kind.as_str() {
            "response.output_text.delta" | "response.refusal.delta" => {
                let delta = event.delta.ok_or_else(|| invalid(DELTA))?;
                let text = serde_json::from_str(delta.get()).map_err(|_| invalid(DELTA))?;
                Ok(vec![Piece::Text(text)])
            }
            "response.output_item.done" if self.subscription.is_some() => {
                let item = event.item.ok_or_else(|| invalid(ITEM))?;
                if let Some(subscription) = &mut self.subscription {
                    subscription.size += item.get().len();
                    if subscription.size > super::sse::MAX_EVENT {
                        return Err(self.retry("Responses output exceeded the size limit."));
                    }
                    subscription.items.push(item.to_owned());
                }
                Ok(Vec::new())
            }
            "response.done" if self.subscription.is_some() => {
                let response = event.response.ok_or_else(|| invalid(BODY))?;
                self.finish(response.get(), Some("response.completed"))
            }
            "response.completed" | "response.incomplete" => {
                let response = event.response.ok_or_else(|| invalid(BODY))?;
                self.finish(response.get(), Some(event.kind.as_str()))
            }
            _ => Ok(Vec::new()),
        }
    }

    pub(super) fn body(&mut self, raw: &str) -> Result<Vec<Piece>, ModelError> {
        self.finish(raw, None)
    }

    fn finish(&mut self, raw: &str, event: Option<&str>) -> Result<Vec<Piece>, ModelError> {
        if !raw.trim_start().starts_with('{') {
            return Err(invalid(BODY));
        }
        let response: Response = serde_json::from_str(raw).map_err(|_| invalid(BODY))?;
        let mut observations = Observations::new(Format::Responses);
        observations.observe(&response.usage);
        self.prompt = response.usage["input_tokens"].as_u64();
        self.thinking_tokens = response.usage["output_tokens_details"]["reasoning_tokens"].as_u64();
        // A completed response can report usage even when its calls are invalid.
        let account = response
            .account
            .or_else(|| Some(self.subscription.as_ref()?.label.clone()));
        self.usage = observations.usage(response.model, account);
        let counts = Piece::Usage(self.usage.clone());
        if response.error.is_some() {
            return Err(invalid(ERROR));
        }
        let status = response.status.as_ref();
        let mut expects_calls = false;
        let mut incomplete =
            event == Some("response.incomplete") || status.is_some_and(|s| s == "incomplete");
        if let Some(details) = response.incomplete_details {
            if details["reason"] == "content_filter" {
                return Ok(vec![counts, Piece::End(Stop::Refused)]);
            }
            // Translators may always emit {} or {"reason":null}. Keep
            // withholding calls on any other, even unfamiliar, details.
            let placeholder = details.as_object().is_some_and(|fields| {
                fields
                    .iter()
                    .all(|(key, value)| key == "reason" && value.is_null())
            });
            incomplete |= !placeholder;
        }
        for reason in [response.finish_reason, response.stop_reason]
            .into_iter()
            .flatten()
        {
            let reason = reason.as_str().ok_or_else(|| invalid(REASON))?;
            match reason.trim().to_ascii_lowercase().as_str() {
                "content_filter" | "refusal" => return Ok(vec![counts, Piece::End(Stop::Refused)]),
                "length"
                | "max_tokens"
                | "max_output_tokens"
                | "model_context_window_exceeded"
                | "pause_turn"
                | "incomplete" => incomplete = true,
                "tool_use" | "tool_calls" | "function_call" => expects_calls = true,
                "stop" | "end_turn" | "stop_sequence" | "completed" => {}
                _ => return Err(invalid(REASON)),
            }
        }
        if incomplete {
            return Ok(vec![counts, Piece::End(Stop::CutOff)]);
        }
        // Only a terminal SSE event can supply a missing completion status.
        match status {
            Some(s) if s == "completed" => {}
            None if event == Some("response.completed") => {}
            _ => return Err(invalid(STATUS)),
        }

        let streamed = match &mut self.subscription {
            Some(own) if response.output.is_none_or(|output| empty(output.get())) => {
                let items = std::mem::take(&mut own.items);
                Some(serde_json::value::to_raw_value(&items).map_err(|_| invalid(OUTPUT))?)
            }
            _ => None,
        };
        self.output(
            streamed
                .as_deref()
                .or(response.output)
                .ok_or_else(|| invalid(OUTPUT))?,
            counts,
            expects_calls,
        )
    }

    fn output(
        &mut self,
        output: &RawValue,
        counts: Piece,
        expects_calls: bool,
    ) -> Result<Vec<Piece>, ModelError> {
        // A later refusal or cutoff invalidates every call in this answer.
        let output: Vec<&RawValue> =
            serde_json::from_str(output.get()).map_err(|_| invalid(OUTPUT))?;
        let mut items = Vec::new();
        let mut refused = false;
        let mut call_count = 0;
        let mut empty_message = false;
        let mut has_text = false;
        for raw in output {
            // Serde also accepts positional arrays for structs.
            if !raw.get().starts_with('{') {
                return Err(invalid(ITEM));
            }
            let item: Item = serde_json::from_str(raw.get()).map_err(|_| invalid(ITEM))?;
            match item.status.as_deref() {
                Some("incomplete") => return Ok(vec![counts, Piece::End(Stop::CutOff)]),
                Some("completed") | None => {}
                _ => return Err(invalid(ITEM_STATUS)),
            }
            if item.kind == "function_call" {
                call_count += 1;
            }
            if item.kind == "message" {
                let message: Message =
                    serde_json::from_str(raw.get()).map_err(|_| invalid(CONTENT))?;
                if message.refusal.is_some() {
                    return Ok(vec![counts, Piece::End(Stop::Refused)]);
                }
                // Some translators emit a textless assistant placeholder with calls.
                if message.role.as_deref() == Some("assistant")
                    && (message.content.is_null() || message.content == "")
                {
                    empty_message = true;
                    continue;
                }
                for part in message.content.as_array().ok_or_else(|| invalid(CONTENT))? {
                    match part["type"].as_str() {
                        None => return Err(invalid(CONTENT)),
                        Some("output_text") => {
                            let text = part["text"].as_str().ok_or_else(|| invalid(TEXT))?;
                            has_text |= !text.is_empty();
                        }
                        Some("refusal") => {
                            part["refusal"].as_str().ok_or_else(|| invalid(REFUSAL))?;
                            refused = true;
                        }
                        _ => {}
                    }
                }
            }
            items.push((raw, item.kind));
        }
        if self.subscription.is_some() && !refused && !has_text && call_count == 0 {
            return Err(self.retry("ChatGPT completed without an answer."));
        }
        if empty_message && call_count == 0 {
            return Err(invalid(CONTENT));
        }
        if !refused && expects_calls && call_count == 0 {
            return Err(invalid(MISSING_CALL));
        }
        if !refused && call_count > super::MAX_CALLS {
            return Err(self.retry("Responses exceeded the function call limit."));
        }

        let mut pieces = Vec::new();
        let mut calls = BTreeSet::new();
        let mut stop = if refused { Stop::Refused } else { Stop::Done };
        for (raw, kind) in items {
            match kind.as_str() {
                "reasoning" | "message" => {
                    let (provider, raw) = match &self.subscription {
                        // Another account cannot decrypt this reasoning.
                        Some(own) if kind == "reasoning" => {
                            (format!("{CHATGPT_STATE}{}", own.tag), raw.get().to_owned())
                        }
                        Some(_) => (
                            Format::Responses.name().into(),
                            psyche_outlets::wire::without_id(raw.get())
                                .map_err(|_| invalid(ITEM))?,
                        ),
                        None => (Format::Responses.name().into(), raw.get().to_owned()),
                    };
                    pieces.push(Piece::Block(Block::Opaque {
                        provider,
                        model: self.model.clone(),
                        raw: Json(raw),
                    }));
                }
                "function_call" if !refused => {
                    let mut call = Self::call(raw, &mut calls)?;
                    if let (Some(_), Block::Call { item_id, .. }) = (&self.subscription, &mut call)
                    {
                        *item_id = None;
                    }
                    pieces.push(Piece::Block(call));
                    stop = Stop::Calls;
                }
                _ => {}
            }
        }
        pieces.extend([counts, Piece::End(stop)]);
        Ok(pieces)
    }
}
