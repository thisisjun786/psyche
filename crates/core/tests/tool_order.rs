// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
#[allow(dead_code)]
#[path = "stop_work/rpc.rs"]
mod rpc;
mod support;

use psyche_record::Sessions;
use psyche_types::{Entry, Format, How, Owner, PENDING_RESULT, SessionKey};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use support::Gateway;

fn reply<'a>(format: Format, calls: impl IntoIterator<Item = (&'a str, &'a str, Value)>) -> String {
    let events = match format {
        Format::Messages => {
            let mut blocks: Vec<_> = calls
                .into_iter()
                .map(|(id, name, args)| json!({"type":"tool_use","id":id,"name":name,"input":args}))
                .collect();
            let stop = if blocks.is_empty() {
                blocks.push(json!({"type":"text","text":"finished"}));
                "end_turn"
            } else {
                "tool_use"
            };
            let mut events = vec![json!({"type":"message_start","message":{}})];
            for (index, block) in blocks.into_iter().enumerate() {
                events.push(
                    json!({"type":"content_block_start","index":index,"content_block":block}),
                );
                events.push(json!({"type":"content_block_stop","index":index}));
            }
            events.push(json!({"type":"message_delta","delta":{"stop_reason":stop}}));
            events.push(json!({"type":"message_stop"}));
            events
        }
        Format::Responses => {
            let mut output = vec![];
            for (id, name, args) in calls {
                output.push(json!({
                    "type":"function_call","call_id":id,"name":name,"arguments":args.to_string()
                }));
            }
            if output.is_empty() {
                output.push(json!({"type":"message","role":"assistant",
                    "content":[{"type":"output_text","text":"finished"}]}));
            }
            vec![json!({"type":"response.completed","response":{"output":output}})]
        }
    };
    events.iter().map(|e| format!("data: {e}\n\n")).collect()
}

fn parent_key() -> SessionKey {
    SessionKey {
        owner: Owner::new("psyche", "local", "core").unwrap(),
        name: "parent".into(),
    }
}

fn run_all(root: &Path, format: Format, gateway: &Gateway) {
    let output = support::binary()
        .env_clear()
        .current_dir(root.join("work"))
        .env("PSYCHE_HOME", root)
        .env("ICARUS_BASE_URL", gateway.base_url())
        .env("ICARUS_API_KEY", "fixture-only")
        .env("PSYCHE_FORMAT", format.name())
        .env("PSYCHE_ENGINES", "none")
        .args([
            "run",
            "--session",
            "parent",
            "--model",
            "fixture",
            "--allow",
            "all",
            "go",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn shell_and_read_with_immediate_permission_run_in_order_without_pending() {
    for format in [Format::Messages, Format::Responses] {
        let root = tempfile::tempdir().unwrap();
        let work = root.path().join("work");
        fs::create_dir(&work).unwrap();
        fs::write(work.join("note.txt"), "hello\n").unwrap();
        let calls = [
            ("s1", "shell", json!({"command": "printf shell-ok"})),
            ("r1", "read", json!({"path": "note.txt"})),
        ];
        let gateway = Gateway::new(vec![reply(format, calls), reply(format, [])]);
        run_all(root.path(), format, &gateway);

        let requests = gateway.requests();
        assert_eq!(requests.len(), 2);
        let second = requests[1].to_string();
        assert!(!second.contains(PENDING_RESULT), "{second}");
        assert!(second.contains("shell-ok"), "{second}");
        assert!(second.contains("hello\\n"), "{second}");

        let items = Sessions::at(root.path().join("sessions"))
            .entries(&parent_key())
            .unwrap()
            .items;
        assert!(
            !items
                .iter()
                .any(|i| matches!(i.event, Entry::Pending { .. } | Entry::LateTool { .. })),
            "unexpected Pending or LateTool in journal for {format:?}"
        );
        let results: Vec<_> = items
            .iter()
            .filter_map(|i| match &i.event {
                Entry::ToolResult { id, how, text, .. } => Some((id.as_str(), *how, text.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].0, "s1");
        assert_eq!(results[0].1, How::Done);
        assert!(results[0].2.contains("shell-ok"), "{:?}", results[0]);
        assert_eq!(results[1].0, "r1");
        assert_eq!(results[1].1, How::Done);
        assert_eq!(results[1].2, "hello\n");
    }
}

#[test]
fn edit_and_read_with_immediate_permission_sees_the_edited_file() {
    for format in [Format::Messages, Format::Responses] {
        let root = tempfile::tempdir().unwrap();
        let work = root.path().join("work");
        fs::create_dir(&work).unwrap();
        fs::write(work.join("note.txt"), "before\n").unwrap();
        let calls = [
            (
                "e1",
                "edit",
                json!({
                    "path": "note.txt",
                    "edits": [{"oldText": "before", "newText": "after"}]
                }),
            ),
            ("r1", "read", json!({"path": "note.txt"})),
        ];
        let gateway = Gateway::new(vec![reply(format, calls), reply(format, [])]);
        run_all(root.path(), format, &gateway);

        let requests = gateway.requests();
        assert_eq!(requests.len(), 2);
        let second = requests[1].to_string();
        assert!(!second.contains(PENDING_RESULT), "{second}");
        assert!(second.contains("after\\n"), "{second}");

        let items = Sessions::at(root.path().join("sessions"))
            .entries(&parent_key())
            .unwrap()
            .items;
        assert!(
            !items
                .iter()
                .any(|i| matches!(i.event, Entry::Pending { .. } | Entry::LateTool { .. })),
            "unexpected Pending or LateTool in journal for {format:?}"
        );
        let read_result = items
            .iter()
            .find_map(|i| match &i.event {
                Entry::ToolResult { id, how, text, .. } if id == "r1" => {
                    Some((*how, text.as_str()))
                }
                _ => None,
            })
            .expect("missing read result");
        assert_eq!(read_result, (How::Done, "after\n"));
    }
}

#[test]
fn open_question_to_person_still_allows_following_read_to_complete() {
    for format in [Format::Messages, Format::Responses] {
        let root = tempfile::tempdir().unwrap();
        let work = root.path().join("work");
        fs::create_dir(&work).unwrap();
        fs::write(work.join("note.txt"), "open-read\n").unwrap();
        let calls = [
            ("s1", "shell", json!({"command": "echo should-not-run"})),
            ("r1", "read", json!({"path": "note.txt"})),
        ];
        let gateway = Gateway::new(vec![reply(format, calls), reply(format, [])]);
        let mut rpc = rpc::Rpc::open(root.path(), &gateway, format);
        let run = rpc.prompt("go");

        let question = rpc.until("permission");
        assert_eq!(question["call"], "s1");

        // Leave s1 unanswered and confirm the following read still completes.
        let read_done = rpc.until("tool_ended");
        assert_eq!(read_done["call"], "r1");
        assert_eq!(read_done["outcome"], "done");

        rpc.send(json!({
            "type": "decision",
            "id": 2,
            "run": run,
            "act": question["act"],
            "revision": question["revision"],
            "permission": question["permission"],
            "allow": false
        }));
        let decision = rpc.until("decision");
        assert_eq!(decision["id"], 2);
        assert_eq!(decision["taken"], true);
        rpc.until("done");
        rpc.finish(0);

        let items = Sessions::at(root.path().join("sessions"))
            .entries(&parent_key())
            .unwrap()
            .items;
        let read_item = items
            .iter()
            .find_map(|i| match &i.event {
                Entry::ToolResult { id, how, text, .. } if id == "r1" => {
                    Some((*how, text.as_str()))
                }
                _ => None,
            })
            .expect("missing read result");
        assert_eq!(read_item, (How::Done, "open-read\n"));
        let shell_outcome = items
            .iter()
            .find_map(|i| match &i.event {
                Entry::ToolResult { id, how, .. } | Entry::LateTool { id, how, .. }
                    if id == "s1" =>
                {
                    Some(*how)
                }
                _ => None,
            })
            .expect("missing shell result");
        assert_eq!(shell_outcome, How::Blocked);
    }
}
