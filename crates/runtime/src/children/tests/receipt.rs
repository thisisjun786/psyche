// SPDX-License-Identifier: AGPL-3.0-only
//! What the receipt of a worker says about commands in the background.
use super::*;
use crate::children::WorkerReceipt;

fn push(items: &mut Vec<Item>, event: Entry) {
    let seq = items.len() as u64 + 1;
    items.push(Item {
        seq,
        revision: 1,
        at: At(1),
        run: RUN,
        event,
    });
}

fn called(items: &mut Vec<Item>, tool: &str, args: &str, result: ActResult) {
    let mut answer = calls(&["a"]);
    if let Entry::Answer { answer, .. } = &mut answer {
        answer.blocks = vec![Block::Call {
            id: "a".into(),
            item_id: None,
            tool: tool.into(),
            args: Json(args.into()),
        }];
    }
    push(items, answer);
    push(items, result.into_entry("a".into()));
}

#[test]
fn a_command_in_the_background_shows_how_it_ended_and_not_that_it_started() {
    let root = Sandbox::new();
    let mut parent = vec![];
    push(&mut parent, opening("p", grant(&root.0), None));
    push(&mut parent, calls(&["a"]));
    push(&mut parent, Entry::ChildStarted(start("a", grant(&root.0))));
    let started = || ActResult::Completed("Started task-3 in the background.".into());
    const ARGS: &str = r#"{"command":"make","background":true}"#;
    for (report, how) in [
        (None, How::Unknown),
        (Some("is running for 1 s."), How::Unknown),
        (Some("finished after 1 s."), How::Done),
        (Some("failed after 1 s."), How::Failed),
        (
            Some("was stopped, so its effects may be partial."),
            How::Cut,
        ),
    ] {
        let mut worker = vec![];
        push(&mut worker, opening("a", grant(&root.0), None));
        called(&mut worker, "shell", ARGS, started());
        if let Some(report) = report {
            let text = format!("task-3 shell `make` {report}");
            let args = r#"{"id":"task-3"}"#;
            called(&mut worker, "task_output", args, ActResult::Completed(text));
        }
        // An answer that came after a later one is as good.
        let late = match worker.last().unwrap().event.clone() {
            Entry::ToolResult {
                id,
                text,
                how,
                view,
                from,
                gaps,
                repeats,
                files,
            } => Entry::LateTool {
                id,
                text,
                how,
                view,
                from,
                gaps,
                repeats,
                files,
            },
            _ => unreachable!(),
        };
        worker.last_mut().unwrap().event = late;
        let call = WorkerReceipt::started(&parent).next().unwrap();
        let receipt = WorkerReceipt::read(&parent, call, &worker);
        assert_eq!(receipt.evidence[0].tool, "shell");
        assert_eq!(receipt.evidence[0].how, how, "{report:?}");
    }
}
