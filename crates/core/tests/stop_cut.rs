// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
#[path = "stop_work/cuts.rs"]
mod cuts;
#[path = "stop_work/rpc.rs"]
mod rpc;
mod support;

use psyche_record::Sessions;
use psyche_types::{Entry, Format, How};
use rpc::{Rpc, reply};
use serde_json::{Value, json};
use support::Gateway;

fn first_reply(format: Format, scene: &str) -> String {
    let args = match scene {
        "shell" => json!({"command":"echo hello"}),
        "delegate" => json!({"name":"east","task":"Walk east."}),
        "retry" => {
            let failure = match format {
                Format::Messages => json!({"type":"error","error":{"type":"server_error"}}),
                Format::Responses => {
                    json!({"type":"response.failed","response":{"error":{"code":"server_error"}}})
                }
            };
            return format!("data: {failure}\n\n");
        }
        _ => unreachable!(),
    };
    reply(format, Some(("walk", scene, args)))
}

fn closure(rpc: &Rpc, question: &Value) {
    let closed = rpc.until("permission_closed");
    for key in ["run", "permission", "act", "revision"] {
        assert_eq!(closed[key], question[key]);
    }
    let result = rpc.until("tool_ended");
    assert_eq!(result["call"], question["call"]);
    assert_eq!(result["outcome"], "blocked");
}

fn sweep(format: Format, scene: &str) {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("work")).unwrap();
    let gateway = Gateway::new(vec![first_reply(format, scene)]);
    let mut rpc = Rpc::open(root.path(), &gateway, format);
    let run = rpc.prompt("Go.");
    let question = if scene == "retry" {
        rpc.until("retrying");
        None
    } else {
        Some(rpc.until("permission"))
    };
    rpc.send(json!({"type":"stop","id":2,"run":run}));
    if let Some(q) = &question {
        closure(&rpc, q);
    }
    assert_eq!(rpc.until("stopped")["run"], run);
    rpc.finish(130);
    assert_eq!(gateway.requests().len(), 1);

    let sessions = Sessions::at(root.path().join("sessions"));
    let mut cuts = 0;
    cuts::each(root.path(), |completed| {
        cuts += 1;
        let prefix = sessions.entries(&cuts::parent()).unwrap().items;
        let closed = |item: &psyche_types::Item| matches!(item.event, Entry::QuestionClosed { .. });
        let gateway = Gateway::new(vec![reply(format, None)]);
        let mut next = Rpc::open(root.path(), &gateway, format);
        if !completed {
            assert_eq!(next.until("status")["run"], run);
            // A closure already in the prefix belongs to history. Only a
            // closure written during this opening belongs on the live pipe.
            if let Some(q) = &question
                && !prefix.iter().any(closed)
            {
                closure(&next, q);
            }
            assert_eq!(next.until("stopped")["run"], run);
        }
        assert_ne!(next.prompt("And now?"), run);
        assert_eq!(next.until("done")["answer"], "fresh-answer");
        next.finish(0);
        let sent = gateway.requests();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].to_string().matches("And now?").count(), 1);
        let history = sessions.entries(&cuts::parent()).unwrap().items;
        let count = usize::from(question.is_some());
        assert_eq!(history.iter().filter(|i| closed(i)).count(), count);
        let blocked = history.iter().filter(
            |i| matches!(&i.event, Entry::ToolResult { id, how: How::Blocked, .. } if id == "walk"),
        );
        assert_eq!(blocked.count(), count);
    });
    assert!(cuts >= 3);
}

#[test]
fn open_questions() {
    for format in [Format::Messages, Format::Responses] {
        for tool in ["shell", "delegate"] {
            sweep(format, tool);
        }
    }
}

#[test]
fn retry_wait() {
    for format in [Format::Messages, Format::Responses] {
        sweep(format, "retry");
    }
}
