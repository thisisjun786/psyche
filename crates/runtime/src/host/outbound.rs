// SPDX-License-Identifier: AGPL-3.0-only
//! Items the journal of an earlier version holds for itself alone.
use psys_types::{Block, Request};

const MASKED_THINKING: &str = "psyche_masked_thinking";

/// While masking was on, thinking with a hidden value lost its signature and
/// was kept under a private type. No provider accepts that type, so leave it
/// out of the request. Everything else goes to the adapter as recorded.
pub(crate) fn drop_private_items(request: &mut Request) {
    #[derive(serde::Deserialize)]
    struct Kind {
        r#type: String,
    }
    for message in &mut request.messages {
        message.blocks.retain(|block| {
            let Block::Opaque { raw, .. } = block else {
                return true;
            };
            // Parse only an item that can match.
            !raw.0.contains(MASKED_THINKING)
                || serde_json::from_str::<Kind>(&raw.0)
                    .map_or(true, |item| item.r#type != MASKED_THINKING)
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use psys_types::*;

    #[test]
    fn only_the_private_item_of_an_old_journal_stays_out_of_a_request() {
        let opaque = |raw: &str| Block::Opaque {
            model: "example".into(),
            provider: Format::Messages.name().into(),
            raw: Json(raw.into()),
        };
        let call = |args: &str| Block::Call {
            id: "call".into(),
            item_id: None,
            tool: "read".into(),
            args: Json(args.into()),
        };
        // Carriers, private type names in ordinary data and spacing all stay.
        let kept = vec![
            Block::Text("Search for psyche_masked_thinking.".into()),
            opaque(
                r#"{ "type":"thinking","thinking":"psyche_masked_thinking","signature":"c2ln" }"#,
            ),
            opaque(r#"{"type":"reasoning","encrypted_content":"hub-claude1:e30=","summary":[]}"#),
            opaque(r#"{"signature":"psyche_masked_thinking"}"#),
            call(r#"{"type":"psyche_masked_thinking","value":"hub-claude1:e30="}"#),
        ];
        let mut blocks = kept.clone();
        blocks.insert(
            1,
            opaque(r#"{"type":"psyche_masked_thinking","thinking":"plan"}"#),
        );
        let mut request = Request {
            model: "example".into(),
            effort: String::new(),
            thinking: None,
            max_output: 1,
            lane: Lane("lane".into()),
            affinity: Affinity::Lane(Lane("lane".into())),
            instructions: Default::default(),
            tools: vec![],
            messages: vec![ConversationItem {
                role: Role::Assistant,
                blocks,
            }],
            shape: None,
        };
        drop_private_items(&mut request);
        assert_eq!(request.messages[0].blocks, kept);
    }
}
