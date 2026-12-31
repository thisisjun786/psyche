// SPDX-License-Identifier: AGPL-3.0-only
//! A recorded conversation as data, for a client that takes only text and
//! images. JSON escaping keeps a message from posing as another turn or as a
//! command of the client.
use super::turn::{Message, Role};
use crate::live::failure;
use psys_types::ModelError;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json, value::RawValue};

/// Any recorded block. A tagged enum could not keep the arguments' own bytes.
#[derive(Deserialize)]
struct Part {
    #[serde(rename = "type")]
    kind: String,
    text: Option<String>,
    source: Option<Source>,
    id: Option<String>,
    name: Option<String>,
    input: Option<Box<RawValue>>,
    tool_use_id: Option<String>,
    content: Option<String>,
    #[serde(default)]
    is_error: bool,
}

#[derive(Deserialize)]
struct Source {
    media_type: String,
    data: String,
}

impl Part {
    fn show(self, images: &mut Vec<Value>) -> Option<Shown> {
        Some(match self.kind.as_str() {
            "text" => Shown::Text(self.text?),
            "image" => {
                let Source { media_type, data } = self.source?;
                images.push(json!({"type":"image", "data":data, "mimeType":media_type}));
                Shown::Image(images.len())
            }
            "tool_use" => Shown::Call {
                id: self.id?,
                name: self.name?,
                arguments: self.input?,
            },
            "tool_result" => Shown::Result {
                id: self.tool_use_id?,
                text: self.content?,
                error: self.is_error,
            },
            _ => return None,
        })
    }
}

#[derive(Serialize)]
pub(super) struct Said {
    role: Role,
    content: Vec<Shown>,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Shown {
    Text(String),
    /// The number of an image that follows the document, counted from 1.
    Image(usize),
    Call {
        id: String,
        name: String,
        arguments: Box<RawValue>,
    },
    Result {
        id: String,
        text: String,
        error: bool,
    },
}

/// The turns of a conversation, and their images as the client's own blocks.
pub(super) fn conversation(messages: &[Message]) -> Result<(Vec<Said>, Vec<Value>), ModelError> {
    let mut images = Vec::new();
    let mut conversation = Vec::new();
    for message in messages {
        let mut content = Vec::new();
        for block in &message.blocks {
            let part: Option<Part> = serde_json::from_str(block.get()).ok();
            let shown = part.and_then(|part| part.show(&mut images));
            content.push(shown.ok_or_else(failure::invalid_wire)?);
        }
        conversation.push(Said {
            role: message.role,
            content,
        });
    }
    Ok((conversation, images))
}
