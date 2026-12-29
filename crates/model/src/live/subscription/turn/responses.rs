// SPDX-License-Identifier: AGPL-3.0-only
//! The same split for a recorded Responses request. Every input item counts as
//! one message, because a call and its result are items of their own.
use super::{Answered, Message, Role, Thinking, Tool, Turn, mark};
use serde::Deserialize;
use serde_json::{Value, value::RawValue};

#[derive(Deserialize)]
struct Body<'a> {
    model: String,
    max_output_tokens: u32,
    #[serde(default)]
    reasoning: Value,
    #[serde(borrow)]
    text: Option<Text<'a>>,
    #[serde(borrow, default)]
    tools: Vec<Declared<'a>>,
    #[serde(default)]
    instructions: String,
    #[serde(borrow)]
    input: Vec<&'a RawValue>,
}

#[derive(Deserialize)]
struct Declared<'a> {
    name: String,
    description: String,
    #[serde(borrow)]
    parameters: &'a RawValue,
}

#[derive(Deserialize)]
struct Text<'a> {
    #[serde(borrow)]
    format: Shape<'a>,
}

#[derive(Deserialize)]
struct Shape<'a> {
    strict: bool,
    #[serde(borrow)]
    schema: &'a RawValue,
}

fn message(raw: &RawValue) -> Option<Message<'_>> {
    #[derive(Deserialize)]
    struct Item {
        #[serde(rename = "type")]
        kind: Option<String>,
        role: Option<Role>,
        call_id: Option<String>,
        output: Option<String>,
    }
    let item: Item = serde_json::from_str(raw.get()).ok()?;
    let results = match item.kind.as_deref() {
        Some("function_call_output") => Some(vec![Answered {
            id: item.call_id?,
            text: item.output?,
            // The recorded form has no mark for a failure. The text says it.
            error: false,
        }]),
        _ => None,
    };
    Some(Message {
        mark: mark(raw.get().as_bytes()),
        role: match &results {
            Some(_) => Role::User,
            None => item.role.unwrap_or(Role::Assistant),
        },
        blocks: vec![raw],
        answers_tools: results.is_some(),
        results,
    })
}

pub(super) fn parse(plain: &[u8]) -> Option<Turn<'_>> {
    let body: Body = serde_json::from_slice(plain).ok()?;
    let first = body.input.first()?;
    // The borrowed value lies inside `plain`, so the distance is its offset.
    let offset = (first.get().as_ptr() as usize).checked_sub(plain.as_ptr() as usize)?;
    let messages: Vec<_> = body
        .input
        .iter()
        .copied()
        .map(message)
        .collect::<Option<_>>()?;
    if messages.last()?.role != Role::User {
        return None;
    }
    let mut system = body.instructions;
    let mut schema = None;
    if let Some(Text { format }) = body.text {
        if format.strict {
            schema = Some(format.schema.get().to_owned());
        } else {
            // The client always asks for strict answers, and the provider
            // refuses optional fields there. The host checks the answer.
            system.push_str("\n\nAnswer only with JSON that matches this schema:\n");
            system.push_str(format.schema.get());
        }
    }
    Some(Turn {
        model: body.model,
        max_output: body.max_output_tokens,
        thinking: Thinking::Unset,
        effort: body.reasoning["effort"].as_str().map(Into::into),
        schema,
        tools: body
            .tools
            .into_iter()
            .map(|tool| Tool {
                name: tool.name,
                description: tool.description,
                input_schema: tool.parameters,
            })
            .collect(),
        system,
        head: mark(plain.get(..offset)?),
        messages,
    })
}
