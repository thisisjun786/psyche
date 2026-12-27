// SPDX-License-Identifier: MIT
use psyche_types::{Block, Call, Entry, How, Item, QuestionWhy, RunId, Stop};
use std::collections::HashMap;

// A new provider id does not make an uncertain outward operation safe to repeat.
// Match arguments structurally so whitespace and object order cannot hide a retry.
pub(super) fn uncertain(items: &[Item], run: RunId, call: &Call) -> bool {
    let mut proposals = HashMap::new();
    let mut outstanding = false;
    let mut question = None;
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
                    outstanding = true;
                    question = None;
                }
            }
            // Asking for permission advances the revision. Only this act
            // can carry its prior risk acknowledgement across that step.
            Entry::Question {
                id,
                why: QuestionWhy::Unknown,
                call: prior,
                ..
            } if item.run == run
                && prior.act.id == call.act.id
                && prior.act.rev.checked_add(1) == Some(call.act.rev)
                && prior.act.kind == call.act.kind
                && prior.tool == call.tool
                && prior.args == call.args =>
            {
                question = Some(*id);
            }
            Entry::QuestionClosed { id, yes: true } if item.run == run && Some(*id) == question => {
                outstanding = false;
            }
            _ => {}
        }
    }
    outstanding
}
