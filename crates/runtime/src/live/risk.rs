// SPDX-License-Identifier: AGPL-3.0-only
use psyche_types::{
    Block, Call, ChildHow, ChildSettled, Entry, How, Item, QuestionWhy, RunId, Stop,
};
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
            Entry::ChildSettled(ChildSettled {
                call_id: id,
                how: ChildHow::Unknown | ChildHow::Cut,
                ..
            })
            | Entry::ToolResult {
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
                        || same_arguments(&call.tool, &previous.0, args.as_ref()))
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

// Renaming a child or changing the proposed tool list does not settle
// an earlier attempt to perform the same delegated task.
fn same_arguments(tool: &str, prior: &str, current: Option<&serde_json::Value>) -> bool {
    let (Ok(old), Some(new)) = (serde_json::from_str::<serde_json::Value>(prior), current) else {
        return false;
    };
    if tool == super::delegation::NAME
        && let Some(task) = old.get("task").and_then(|value| value.as_str())
    {
        // Erasure can replace just part of a delegated message.
        return task.contains(psyche_record::WITHDRAWN) || new.get("task") == old.get("task");
    }
    old == *new
}

#[test]
fn a_partially_withdrawn_task_cannot_rule_out_a_repeat() {
    let prior = serde_json::json!({
        "name": "old",
        "task": format!("send {}", psyche_record::WITHDRAWN),
    });
    let now = serde_json::json!({"name": "new", "task": "send report"});
    assert!(same_arguments("delegate", &prior.to_string(), Some(&now)));
    assert!(!same_arguments("write", &prior.to_string(), Some(&now)));
}
