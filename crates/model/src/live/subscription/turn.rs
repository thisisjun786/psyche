// SPDX-License-Identifier: AGPL-3.0-only
//! One recorded request, split into what a client needs to know.
mod responses;

use crate::live::failure::invalid_wire;
use psys_types::{Format, ModelError, Piece};
use serde::{Deserialize, Serialize};
use serde_json::{Value, value::RawValue};
use sha2::{Digest, Sha256};

pub(super) type Mark = [u8; 32];

#[derive(Deserialize)]
struct Body<'a> {
    model: String,
    max_tokens: u32,
    thinking: Option<Value>,
    #[serde(default)]
    output_config: Value,
    #[serde(borrow, default)]
    tools: Vec<Tool<'a>>,
    #[serde(default)]
    system: Vec<Value>,
    #[serde(borrow)]
    messages: Vec<&'a RawValue>,
}

#[derive(Deserialize)]
pub(super) struct Tool<'a> {
    pub name: String,
    pub description: String,
    #[serde(borrow)]
    pub input_schema: &'a RawValue,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize, Debug)]
#[serde(rename_all = "lowercase")]
pub(super) enum Role {
    User,
    Assistant,
}

pub(super) struct Message<'a> {
    /// Identifies these exact bytes when a later request repeats them.
    pub mark: Mark,
    pub role: Role,
    pub blocks: Vec<&'a RawValue>,
    /// The calls these results answer, if this message holds only results.
    pub results: Option<Vec<Answered>>,
    pub answers_tools: bool,
}

pub(super) struct Answered {
    pub id: String,
    pub text: String,
    pub error: bool,
}

pub(super) enum Thinking {
    Unset,
    Off,
    Budget(u64),
    /// An object that no client has an option for.
    Other,
}

pub(super) struct Turn<'a> {
    pub model: String,
    pub max_output: u32,
    pub thinking: Thinking,
    pub effort: Option<String>,
    pub schema: Option<String>,
    pub tools: Vec<Tool<'a>>,
    pub system: String,
    /// Everything before the conversation. A change needs a new client.
    pub head: Mark,
    pub messages: Vec<Message<'a>>,
}

pub(super) fn mark(bytes: &[u8]) -> Mark {
    Sha256::digest(bytes).into()
}

/// The recorded bytes of an answer in the Messages format, as the next request
/// will repeat them.
pub(super) fn said(pieces: &[Piece]) -> Result<Mark, ModelError> {
    let mut blocks = Vec::new();
    for piece in pieces {
        if let Piece::Block(block) = piece {
            blocks.push(psys_outlets::wire::messages_block(block)?);
        }
    }
    Ok(mark(
        format!(r#"{{"role":"assistant","content":[{}]}}"#, blocks.join(",")).as_bytes(),
    ))
}

impl<'a> Message<'a> {
    fn read(raw: &'a RawValue) -> Option<Self> {
        #[derive(Deserialize)]
        struct Whole<'a> {
            role: Role,
            #[serde(borrow)]
            content: Vec<&'a RawValue>,
        }
        #[derive(Deserialize)]
        struct Outcome {
            #[serde(rename = "type")]
            kind: String,
            tool_use_id: Option<String>,
            content: Option<Value>,
            #[serde(default)]
            is_error: bool,
        }
        let Whole { role, content } = serde_json::from_str(raw.get()).ok()?;
        let mut results = Some(Vec::new());
        let mut answers_tools = false;
        for block in &content {
            let block: Outcome = serde_json::from_str(block.get()).ok()?;
            let answered = match (block.kind.as_str(), block.tool_use_id, block.content) {
                ("tool_result", Some(id), Some(Value::String(text))) => {
                    answers_tools = true;
                    Some(Answered {
                        id,
                        text,
                        error: block.is_error,
                    })
                }
                _ => None,
            };
            results = results.zip(answered).map(|(mut all, one)| {
                all.push(one);
                all
            });
        }
        Some(Self {
            mark: mark(raw.get().as_bytes()),
            role,
            blocks: content,
            results: results.filter(|all| !all.is_empty()),
            answers_tools,
        })
    }
}

impl<'a> Turn<'a> {
    /// The thinking setting for a client whose only option is one level. The
    /// client judges the word. The error is a setting that is no level at all.
    pub fn level(&self) -> Result<Option<&str>, ()> {
        match (&self.thinking, self.effort.as_deref()) {
            (Thinking::Unset, effort) => Ok(effort),
            (Thinking::Off, None) => Ok(Some("none")),
            _ => Err(()),
        }
    }

    pub fn read(plain: &'a [u8], format: Format) -> Result<Self, ModelError> {
        match format {
            Format::Messages => Self::parse(plain),
            Format::Responses => responses::parse(plain),
        }
        .ok_or_else(invalid_wire)
    }

    fn parse(plain: &'a [u8]) -> Option<Self> {
        let body: Body = serde_json::from_slice(plain).ok()?;
        let first = body.messages.first()?;
        // The borrowed value lies inside `plain`, so the distance is its offset.
        let offset = (first.get().as_ptr() as usize).checked_sub(plain.as_ptr() as usize)?;
        let system: Vec<_> = body
            .system
            .iter()
            .filter_map(|b| b["text"].as_str())
            .collect();
        let thinking = match &body.thinking {
            Some(object) if object["type"] == "disabled" => Thinking::Off,
            // The provider decides, as it does without the setting.
            Some(object) if object["type"] == "adaptive" => Thinking::Unset,
            Some(object) => object["budget_tokens"]
                .as_u64()
                .map_or(Thinking::Other, Thinking::Budget),
            None => Thinking::Unset,
        };
        let schema = &body.output_config["format"]["schema"];
        let messages: Vec<_> = body
            .messages
            .iter()
            .copied()
            .map(Message::read)
            .collect::<Option<_>>()?;
        if messages.last()?.role != Role::User {
            return None;
        }
        Some(Self {
            max_output: body.max_tokens,
            thinking,
            effort: body.output_config["effort"].as_str().map(Into::into),
            schema: schema.is_object().then(|| schema.to_string()),
            system: system.join("\n\n"),
            head: mark(plain.get(..offset)?),
            tools: body.tools,
            model: body.model,
            messages,
        })
    }
}
