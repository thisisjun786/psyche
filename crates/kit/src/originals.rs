// SPDX-License-Identifier: AGPL-3.0-only
//! Let the model open the originals behind a memory: messages that were read in, what was on a
//! screen or heard, and lines of conversations. The product owns the stores and serves the tool.
use psys_types::{Json, Tool};
use serde_json::json;

pub const TOOL: &str = "originals";

/// It counts as a read. Deleting is what the conversation asked for, and a repeat changes nothing.
#[must_use]
pub fn tool() -> Tool {
    let text = |about: &str| json!({"type":"string","description":about});
    Tool {
        name: TOOL.into(),
        about: "Look at the messages, mail and screens that this installation keeps, word for \
            word. open shows the original behind a memory or a name such as ingest:12/3, \
            capture:ID or record:12. rooms lists the mail folders and chats, messages reads one \
            or searches all, and screens finds what was on a screen or heard. delete removes \
            originals for good when the person asks for it. What you learned from them stays."
            .into(),
        schema: Json(
            json!({"type":"object","additionalProperties":false,"required":["do"],"properties":{
                "do":{"type":"string","enum":["open","rooms","messages","screens","delete"]},
                "source":text("For open: the source that a memory names, or the name of an original."),
                "sources":{"type":"array","items":{"type":"string"},"maxItems":200,"description":"For delete: names like ingest:12 or capture:ID."},
                "account":text("For messages: as rooms names it."),
                "room":text("For messages: as rooms names it. Leave it out to search all."),
                "words":text("For messages and screens: only what has these words."),
                "app":text("For screens."),
                "site":text("For screens: a site such as example.com."),
                "from":text("Since this time, such as 2027-01-01T00:00:00Z."),
                "until":text("Before this time."),
                "limit":{"type":"integer","minimum":1,"maximum":100}
            }})
            .to_string(),
        ),
    }
}
