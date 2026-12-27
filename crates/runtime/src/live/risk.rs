// SPDX-License-Identifier: MIT
use psyche_types::{Block, Call, Entry, How, Item, Stop};
use std::collections::HashMap;

// A new provider id does not make an uncertain outward operation safe to repeat.
// Match arguments structurally so whitespace and object order cannot hide a retry.
pub(super) fn uncertain(items: &[Item], call: &Call) -> bool {
    let mut proposals = HashMap::new();
    let args = serde_json::from_str::<serde_json::Value>(&call.args).ok();
    for item in items {
        match &item.event {
            Entry::Answer { answer, .. } if answer.end == Some(Stop::Calls) => {
                for block in &answer.blocks {
                    if let Block::Call { id, tool, args, .. } = block {
                        proposals.insert((item.run, id), (tool, args));
                    }
                }
            }
            Entry::ToolResult {
                id,
                how: How::Unknown | How::Cut,
                ..
            }
            | Entry::LateTool {
                id,
                how: How::Unknown | How::Cut,
                ..
            } => {
                if let Some((tool, previous)) = proposals.get(&(item.run, id))
                    && **tool == call.tool
                    // Once erased, the previous arguments cannot prove a
                    // different operation. Ask before risking a repeat.
                    && (previous.0 == psyche_record::MASKED_ARGUMENTS
                        || previous.0 == call.args
                        || args.as_ref().is_some_and(|value| {
                            serde_json::from_str::<serde_json::Value>(&previous.0)
                                .is_ok_and(|old| old == *value)
                        }))
                {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}
