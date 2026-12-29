// SPDX-License-Identifier: AGPL-3.0-only
//! A recorded conversation in the form the client resumes from. It keeps each
//! block's bytes, so a new client can still use the provider's prompt cache.
use super::mcp;
use crate::live::{
    failure::malformed,
    subscription::{
        clock,
        turn::{Message, Role, mark},
    },
};
use psyche_types::ModelError;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use std::path::Path;

#[derive(Serialize)]
struct Counts {
    input_tokens: u64,
    output_tokens: u64,
}

#[derive(Serialize)]
struct Said<'a> {
    role: Role,
    content: Vec<Box<RawValue>>,
    #[serde(flatten)]
    reply: Option<Reply<'a>>,
}

#[derive(Serialize)]
struct Reply<'a> {
    id: String,
    #[serde(rename = "type")]
    kind: &'a str,
    model: &'a str,
    stop_reason: Option<&'a str>,
    stop_sequence: Option<&'a str>,
    usage: Counts,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Row<'a> {
    parent_uuid: Option<&'a str>,
    is_sidechain: bool,
    user_type: &'a str,
    cwd: &'a str,
    session_id: &'a str,
    version: &'a str,
    #[serde(rename = "type")]
    kind: Role,
    message: Said<'a>,
    uuid: &'a str,
    timestamp: &'a str,
}

/// Name the tool as the model saw it, without touching the arguments.
fn shown(block: &RawValue) -> Option<Box<RawValue>> {
    #[derive(Deserialize)]
    struct Kind {
        #[serde(rename = "type")]
        kind: String,
    }
    #[derive(Deserialize, Serialize)]
    struct Call<'a> {
        #[serde(rename = "type")]
        kind: String,
        id: String,
        name: String,
        #[serde(borrow)]
        input: &'a RawValue,
    }
    let Kind { kind } = serde_json::from_str(block.get()).ok()?;
    if kind != "tool_use" {
        return Some(block.to_owned());
    }
    let mut call: Call = serde_json::from_str(block.get()).ok()?;
    call.name = mcp::seen(&call.name);
    serde_json::value::to_raw_value(&call).ok()
}

/// A random-looking version 4 UUID. The private folder's name is random.
fn uuid(seed: &str, index: usize) -> String {
    let mut bytes = mark(format!("{seed}\0{index}").as_bytes());
    bytes[6] = bytes[6] & 0x0f | 0x40;
    bytes[8] = bytes[8] & 0x3f | 0x80;
    let hex = base16ct::lower::encode_string(&bytes[..16]);
    [
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..],
    ]
    .join("-")
}

pub(super) fn seed(messages: &[Message], model: &str, folder: &Path) -> Result<String, ModelError> {
    let folder = folder.to_string_lossy();
    let session = uuid(&folder, usize::MAX);
    let now = clock::utc(clock::now());
    let mut parent: Option<String> = None;
    let mut rows = String::new();
    for (index, message) in messages.iter().enumerate() {
        let id = uuid(&folder, index);
        let content = message.blocks.iter().map(|block| shown(block));
        let row = Row {
            parent_uuid: parent.as_deref(),
            is_sidechain: false,
            user_type: "external",
            cwd: &folder,
            session_id: &session,
            version: env!("CARGO_PKG_VERSION"),
            kind: message.role,
            message: Said {
                role: message.role,
                content: content.collect::<Option<_>>().ok_or_else(malformed)?,
                reply: (message.role == Role::Assistant).then(|| Reply {
                    id: format!("msg_{index}"),
                    kind: "message",
                    model,
                    stop_reason: None,
                    stop_sequence: None,
                    usage: Counts {
                        input_tokens: 0,
                        output_tokens: 0,
                    },
                }),
            },
            uuid: &id,
            timestamp: &now,
        };
        rows.push_str(&serde_json::to_string(&row).map_err(|_| malformed())?);
        rows.push('\n');
        parent = Some(id);
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers_are_valid_and_distinct() {
        let ids = [uuid("a", 0), uuid("a", 1), uuid("b", 0)];
        for id in &ids {
            assert_eq!(id.len(), 36);
            assert_eq!(&id[14..15], "4");
        }
        assert!(ids[0] != ids[1] && ids[0] != ids[2]);
    }
}
