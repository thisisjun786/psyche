// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
#![cfg(unix)]

#[path = "stop_work/cuts.rs"]
mod cuts;
#[path = "stop_work/rpc.rs"]
mod rpc;
#[path = "stop_work/standalone.rs"]
mod standalone;
mod support;
#[path = "support/village.rs"]
mod village;
#[path = "stop_work/waiting.rs"]
mod waiting;

use psyche_record::{Entries, Sessions};
use psyche_types::{ChildHow, Entry, Format, How, events::Event};
use rpc::{Rpc, reply};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};
use support::Gateway;

fn shell_settled(journal: &Entries) {
    assert_eq!(journal.launches.len(), 1);
    let results: Vec<_> = journal
        .items
        .iter()
        .filter_map(|i| match &i.event {
            Entry::ToolResult { id, how, .. } | Entry::LateTool { id, how, .. } => {
                Some((id.as_str(), *how))
            }
            _ => None,
        })
        .collect();
    assert!(matches!(
        results.as_slice(),
        [("cmd", How::Cut | How::Unknown)]
    ));
}

fn reopen(root: &Path, format: Format, old: &Value, completed: bool, gateway: &Gateway) -> Entries {
    let before = gateway.requests().len();
    let mut rpc = Rpc::open(root, gateway, format);
    if !completed {
        let status = rpc.until("status");
        assert_eq!(status["id"], 0);
        assert_eq!(&status["run"], old);
        assert_eq!(&rpc.until("stopped")["run"], old);
    }
    let fresh = rpc.prompt("fresh-prompt");
    assert_ne!(&fresh, old);
    let done = rpc.until("done");
    assert_eq!(done["run"], fresh);
    assert_eq!(done["answer"], "fresh-answer");
    rpc.finish(0);
    let requests = gateway.requests();
    assert_eq!(requests.len(), before + 1);
    assert_eq!(
        requests[before].to_string().matches("fresh-prompt").count(),
        1
    );

    let journal = Sessions::at(root.join("sessions"))
        .entries(&cuts::parent())
        .unwrap();
    let mut order = vec![];
    for item in &journal.items {
        let run = item.run.0;
        match &item.event {
            Entry::Loop(Event::Stop) => order.push((run, "stop")),
            Entry::Ended { why, .. } => order.push((run, why.as_str())),
            Entry::Words(_) => order.push((run, "words")),
            Entry::Question { .. } => order.push((run, "question")),
            _ => {}
        }
    }
    let old = old.as_str().unwrap().parse::<u64>().unwrap();
    let fresh = fresh.as_str().unwrap().parse::<u64>().unwrap();
    assert_eq!(
        order,
        [
            (old, "words"),
            (old, "question"),
            (old, "stop"),
            (old, "Stopped"),
            (fresh, "words"),
            (fresh, "Answer"),
        ]
    );
    journal
}

fn child_journal(root: &Path, journal: &Entries) -> Entries {
    let mut starts = vec![];
    let mut ends = vec![];
    for item in &journal.items {
        match &item.event {
            Entry::ChildStarted(start) => starts.push(start),
            Entry::ChildSettled(end) => ends.push(end),
            _ => {}
        }
    }
    assert_eq!(starts.len(), 1);
    assert_eq!(starts[0].call_id, "job");
    assert_eq!(ends.len(), 1);
    assert_eq!(ends[0].call_id, "job");
    assert_eq!(ends[0].how, ChildHow::Cut);
    let child = Sessions::at(root.join("sessions"))
        .entries(&starts[0].child)
        .unwrap();
    assert!(matches!(
        &child.items.last().unwrap().event,
        Entry::Ended { why, .. } if why == "cut"
    ));
    child
}

// Parent Gone precedes child cancellation. Restore each child prefix at
// that boundary, including the in-flight request before the child's Stop.
fn child_cuts(root: &Path, format: Format, run: &Value, parent: &Entries) {
    let sessions = root.join("sessions");
    let key = parent.items.iter().find_map(|i| match &i.event {
        Entry::ChildStarted(start) => Some(&start.child),
        _ => None,
    });
    let key = key.unwrap();
    let (path, bytes) = cuts::journal(&sessions, key);
    let (main, prefix) = cuts::journal(&sessions, &cuts::parent());
    let child = Sessions::at(&sessions).entries(key).unwrap();
    let stop = child
        .items
        .iter()
        .find(|i| matches!(i.event, Entry::Loop(Event::Stop)))
        .unwrap();
    let mut offset = 0;
    let mut count = 0;
    for line in bytes.split_inclusive(|&b| b == b'\n') {
        let batch: Value = serde_json::from_slice(line).unwrap();
        if batch["seq"].as_u64().unwrap() >= stop.seq {
            fs::write(&main, &prefix).unwrap();
            fs::write(&path, &bytes[..offset]).unwrap();
            eprintln!("reopening before child batch {}", batch["seq"]);
            let gateway = Gateway::new(vec![reply(format, None)]);
            let journal = reopen(root, format, run, false, &gateway);
            let recovered = child_journal(root, &journal);
            assert!(recovered.launches.is_empty());
            count += 1;
        }
        offset += line.len();
    }
    assert!(count >= 2);
    fs::write(path, bytes).unwrap();
    fs::write(main, prefix).unwrap();
}

fn scene(format: Format, delegated: bool) {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    fs::create_dir(&work).unwrap();
    let marker = work.join("launches");
    let (entered, running) = std::sync::mpsc::channel();
    let (release, blocked) = std::sync::mpsc::channel();
    let gateway = if delegated {
        let args = json!({"name":"runner","task":"Inspect the river","tools":[]});
        let mut proposal = Some(reply(format, Some(("job", "delegate", args))));
        Gateway::routed(2, move |body| {
            if let Some(first) = proposal.take() {
                return Some(first);
            }
            let text = std::str::from_utf8(body).unwrap();
            if text.contains("fresh-prompt") {
                return Some(reply(format, None));
            }
            assert!(text.contains("Inspect the river"));
            entered.send(()).unwrap();
            blocked.recv_timeout(Duration::from_secs(15)).unwrap();
            None
        })
    } else {
        let shell = json!({"command":"echo started >> launches; exec sleep 60"});
        Gateway::new(vec![reply(format, Some(("cmd", "shell", shell)))])
    };
    let mut rpc = Rpc::open(root.path(), &gateway, format);
    let run = rpc.prompt("initial-prompt");
    let question = rpc.until("permission");
    assert_eq!(
        question["tool"],
        if delegated { "delegate" } else { "shell" }
    );
    rpc.send(json!({
        "type":"decision","id":2,"run":run,"act":question["act"],
        "revision":question["revision"],"permission":question["permission"],"allow":true
    }));
    assert_eq!(rpc.until("decision")["taken"], true);
    // ToolStarted alone does not prove the command reached the worker.
    if delegated {
        running.recv_timeout(Duration::from_secs(15)).unwrap();
    } else {
        let deadline = Instant::now() + Duration::from_secs(15);
        while fs::read_to_string(&marker).unwrap_or_default().is_empty() {
            assert!(Instant::now() < deadline, "shell did not start");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    rpc.send(json!({"type":"stop","id":3,"run":run}));
    assert_eq!(rpc.until("stopped")["run"], run);
    rpc.finish(130);
    assert_eq!(gateway.requests().len(), 1 + usize::from(delegated));
    let original_child = delegated.then(|| {
        release.send(()).unwrap();
        let journal = Sessions::at(root.path().join("sessions"))
            .entries(&cuts::parent())
            .unwrap();
        child_journal(root.path(), &journal)
    });
    let mut first = delegated.then_some(gateway);
    cuts::each(root.path(), |completed| {
        if delegated {
            let parent = Sessions::at(root.path().join("sessions"))
                .entries(&cuts::parent())
                .unwrap();
            if matches!(
                parent.items.last().unwrap().event,
                Entry::Loop(Event::Gone { .. })
            ) {
                child_cuts(root.path(), format, &run, &parent);
            }
        }
        let fresh = first
            .take()
            .unwrap_or_else(|| Gateway::new(vec![reply(format, None)]));
        let journal = reopen(root.path(), format, &run, completed, &fresh);
        if let Some(original) = &original_child {
            let child = child_journal(root.path(), &journal);
            assert_eq!(&child, original);
            assert!(child.launches.is_empty());
        } else {
            assert_eq!(fs::read_to_string(&marker).unwrap(), "started\n");
            shell_settled(&journal);
        }
    });
}

#[test]
fn messages_stop_during_outward_work() {
    scene(Format::Messages, false);
}

#[test]
fn responses_stop_during_outward_work() {
    scene(Format::Responses, false);
}

#[test]
fn messages_stop_during_delegated_work() {
    scene(Format::Messages, true);
}

#[test]
fn responses_stop_during_delegated_work() {
    scene(Format::Responses, true);
}

#[test]
fn refusal_words_belong_only_to_the_accepted_decision_receipt() {
    let format = Format::Responses;
    for (reason, expected) in [
        (None, None),
        (Some(""), None),
        (
            Some("  keep my draft\nfor now  "),
            Some("  keep my draft\nfor now  "),
        ),
        (Some("avoid fixture-only"), Some("avoid «redacted-secret»")),
    ] {
        let root = tempfile::tempdir().unwrap();
        let work = root.path().join("work");
        fs::create_dir(&work).unwrap();
        let gateway = Gateway::new(vec![
            reply(
                format,
                Some(("w", "write", json!({"path":"draft","content":"new"}))),
            ),
            reply(format, None),
        ]);
        let mut rpc = Rpc::open(root.path(), &gateway, format);
        let run = rpc.prompt("propose a write");
        let q = rpc.until("permission");
        let mut decision = json!({"type":"decision","id":2,"run":run,"act":q["act"],
            "revision":q["revision"],"permission":q["permission"],"allow":false});
        if let Some(words) = reason {
            decision["refusal_reason"] = json!(words);
        }
        rpc.send(decision);
        let receipt = rpc.until("decision");
        assert_eq!(receipt["taken"], true);
        assert_eq!(
            receipt.get("refusal_reason").and_then(Value::as_str),
            expected
        );
        assert_eq!(rpc.until("tool_ended")["outcome"], "blocked");
        rpc.until("done");
        rpc.send(json!({"type":"history","id":3}));
        assert!(!rpc.until("history").to_string().contains("keep my draft"));
        rpc.send(json!({"type":"replay","id":4,"after":0}));
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let event = rpc.next_event(deadline);
            assert!(!event.to_string().contains("keep my draft"));
            if event["type"] == "replayed" {
                break;
            }
        }
        rpc.finish(0);
        let (_, bytes) = cuts::journal(&root.path().join("sessions"), &cuts::parent());
        assert!(!String::from_utf8(bytes).unwrap().contains("keep my draft"));
        assert!(!work.join("draft").exists());
        let entries = Sessions::at(root.path().join("sessions"))
            .entries(&cuts::parent())
            .unwrap();
        assert!(entries.launches.is_empty());
        assert!(
            entries
                .items
                .iter()
                .any(|i| matches!(i.event, Entry::QuestionClosed { yes: false, .. }))
        );
        assert!(
            !gateway
                .requests()
                .iter()
                .any(|request| request.to_string().contains("keep my draft"))
        );
    }
}
