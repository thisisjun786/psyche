// SPDX-License-Identifier: AGPL-3.0-only
mod support;

#[path = "stop_work/rpc.rs"]
#[expect(dead_code)]
mod rpc;

use psys_types::Format;
use rpc::Rpc;
use serde_json::json;
use support::Gateway;

fn reply(format: Format, text: &str) -> String {
    let events = match format {
        Format::Messages => vec![
            json!({"type":"message_start","message":{}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":text}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"}}),
            json!({"type":"message_stop"}),
        ],
        Format::Responses => vec![json!({"type":"response.completed","response":{"output":[{
            "type":"message","role":"assistant","content":[{"type":"output_text","text":text}]
        }]}})],
    };
    events.iter().map(|e| format!("data: {e}\n\n")).collect()
}

#[test]
fn configured_window_shortens_before_the_next_turn_without_showing_the_summary() {
    for format in [Format::Messages, Format::Responses] {
        let root = tempfile::tempdir().unwrap();
        let work = root.path().join("work");
        std::fs::create_dir(&work).unwrap();
        let server = Gateway::new(
            ["noted", "private handoff", "final answer"]
                .map(|s| reply(format, s))
                .into(),
        );
        let run = |prompt: &str| {
            let output = support::binary()
                .current_dir(&work)
                .env("PSYCHE_HOME", root.path().join("home"))
                .env("PSYCHE_ENGINES", "none")
                .env("PSYCHE_FORMAT", format.name())
                .env("PSYCHE_CONTEXT_WINDOW", "18384")
                .env("PSYCHE_BACKGROUND_MODEL", "small")
                .env("ICARUS_BASE_URL", server.base_url())
                .env("ICARUS_API_KEY", "local")
                .args(["run", "--session", "long", "--model", "fixture", prompt])
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            String::from_utf8(output.stdout).unwrap()
        };
        assert!(run(&"old inventory ".repeat(800)).contains("noted"));
        let answer = run("current question");
        assert!(!answer.contains("private handoff"));
        assert!(answer.contains("final answer"));
        let sent = server.requests();
        assert_eq!(sent.len(), 3);
        assert_eq!(sent[0]["model"], "fixture");
        assert_eq!(sent[1]["model"], "small");
        assert_eq!(sent[2]["model"], "fixture");
        let summary = sent[1].to_string();
        assert!(summary.contains("old inventory"));
        assert!(summary.contains("concise handoff"));
        let retry = sent[2].to_string();
        assert!(retry.contains("private handoff"));
        assert!(retry.contains("current question"));
        assert!(!retry.contains("old inventory"));
    }
}

#[test]
fn a_large_tool_result_reaches_the_model_in_part() {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let line = format!("{}\n", "inventory ".repeat(20));
    let text = format!("FIRST\n{}LAST\n", line.repeat(1000));
    std::fs::write(work.join("big"), &text).unwrap();
    let call = json!({"type":"response.completed","response":{"output":[{
        "type":"function_call","id":"fc","call_id":"call","name":"read",
        "arguments":json!({"path":"big"}).to_string()}]}});
    let server = Gateway::new(vec![
        format!("data: {call}\n\n"),
        reply(Format::Responses, "done"),
    ]);
    let output = support::binary()
        .current_dir(&work)
        .env("PSYCHE_HOME", root.path().join("home"))
        .env("PSYCHE_ENGINES", "none")
        .env("PSYCHE_FORMAT", "openai-responses")
        .env("ICARUS_BASE_URL", server.base_url())
        .env("ICARUS_API_KEY", "local")
        .args(["run", "--session", "big", "--model", "fixture", "Read it."])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let sent = server.requests();
    let result = sent[1]["input"].as_array().unwrap().last().unwrap()["output"].to_string();
    assert!(result.contains("FIRST") && !result.contains("LAST"));
    assert!(result.contains("more bytes of output omitted"));
    assert!(result.len() < 50 * 1024, "{}", result.len());
    // The journal still holds the whole result.
    let owner = psys_types::Owner::new("psyche", "local", "core").unwrap();
    let key = psys_types::SessionKey {
        owner,
        name: "big".into(),
    };
    let items = psys_session_journal::Sessions::at(root.path().join("home/sessions"))
        .entries(&key)
        .unwrap()
        .items;
    assert!(items.iter().any(|item| matches!(&item.event,
        psys_types::Entry::ToolResult { text: whole, .. } if whole.contains(text.trim_end()))));
}

#[test]
fn a_known_model_shortens_without_a_configured_window() {
    for (model, background, shortened) in [
        ("claude-haiku-4-5", "small", true),
        ("claude-haiku-4-5", "claude-haiku-4-5", true),
        ("fixture", "small", false),
    ] {
        let root = tempfile::tempdir().unwrap();
        let work = root.path().join("work");
        std::fs::create_dir(&work).unwrap();
        let mut replies = ["noted", "handoff", "final answer"]
            .map(|s| reply(Format::Messages, s))
            .to_vec();
        // The provider counts far more than the estimate, close to 200,000.
        replies[0] = replies[0].replace(
            r#""message":{}"#,
            r#""message":{"usage":{"input_tokens":190000,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}"#,
        );
        let server = Gateway::new(replies);
        std::fs::write(work.join("long"), "old inventory ".repeat(7_000)).unwrap();
        for input in [&["--file", "long", "Read this."][..], &["current question"]] {
            let output = support::binary()
                .current_dir(&work)
                .env("PSYCHE_HOME", root.path().join("home"))
                .env("PSYCHE_ENGINES", "none")
                .env("PSYCHE_FORMAT", "anthropic-messages")
                .env("PSYCHE_BACKGROUND_MODEL", background)
                .env("ICARUS_BASE_URL", server.base_url())
                .env("ICARUS_API_KEY", "local")
                .args(["run", "--session", "long", "--model", model])
                .args(input)
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
        }
        let sent = server.requests();
        assert_eq!(sent.len(), if shortened { 3 } else { 2 }, "{model}");
        if shortened {
            // The summary fits the window of the model that writes it.
            let limit = |request: &serde_json::Value| request["max_tokens"].as_u64().unwrap();
            assert_eq!(
                limit(&sent[1]) < limit(&sent[0]),
                background != "small",
                "{background}"
            );
        }
        let last = sent.last().unwrap();
        assert_eq!(last.to_string().contains("old inventory"), !shortened);
    }
}

#[test]
fn exhausted_summary_budget_sends_only_the_original_foreground_request() {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let server = Gateway::new(
        ["noted", "final answer"]
            .map(|s| reply(Format::Responses, s))
            .into(),
    );
    for prompt in [&"old inventory ".repeat(800), "current question"] {
        let output = support::binary()
            .current_dir(&work)
            .env("PSYCHE_HOME", root.path().join("home"))
            .env("PSYCHE_ENGINES", "none")
            .env("PSYCHE_FORMAT", "openai-responses")
            .env("PSYCHE_CONTEXT_WINDOW", "18384")
            .env("PSYCHE_BACKGROUND_CALLS", "0")
            .env("ICARUS_BASE_URL", server.base_url())
            .env("ICARUS_API_KEY", "local")
            .args(["run", "--session", "long", "--model", "fixture", prompt])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        if prompt == "current question" {
            assert!(String::from_utf8_lossy(&output.stdout).contains("final answer"));
            assert!(
                String::from_utf8_lossy(&output.stderr).contains("Summary deferred"),
                "{output:?}"
            );
        }
    }
    let sent = server.requests();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[1]["model"], "fixture");
    assert!(sent[1].to_string().contains("old inventory"));
    assert!(!sent[1].to_string().contains("concise handoff"));
}

#[test]
fn a_real_length_refusal_can_recover_locally_without_a_summary() {
    for failure in [None, Some("model_not_found"), Some("invalid_api_key")] {
        local_recovery(failure);
    }
}

fn local_recovery(failure: Option<&str>) {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let mut replies = vec![
        reply(Format::Responses, "noted"),
        "data: {\"type\":\"error\",\"error\":{\"code\":\"context_length_exceeded\"}}\n\n".into(),
    ];
    if let Some(code) = failure {
        let error = json!({"type":"error","error":{"code":code}});
        replies.push(format!("data: {error}\n\n"));
    }
    replies.push(reply(Format::Responses, "recovered"));
    let server = Gateway::new(replies);
    for prompt in ["prior exchange", "current question"] {
        let output = support::binary()
            .current_dir(&work)
            .env("PSYCHE_HOME", root.path().join("home"))
            .env("PSYCHE_ENGINES", "none")
            .env("PSYCHE_FORMAT", "openai-responses")
            .env(
                "PSYCHE_BACKGROUND_CALLS",
                if failure.is_some() { "1" } else { "0" },
            )
            .env("PSYCHE_BACKGROUND_MODEL", "small")
            .env("ICARUS_BASE_URL", server.base_url())
            .env("ICARUS_API_KEY", "local")
            .args(["run", "--session", "long", "--model", "fixture", prompt])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        if prompt == "current question" {
            assert!(String::from_utf8_lossy(&output.stdout).contains("recovered"));
            assert!(
                String::from_utf8_lossy(&output.stderr).contains(if failure.is_some() {
                    "summary unavailable"
                } else {
                    "Summary deferred"
                }),
                "{output:?}"
            );
        }
    }
    let mut sent = server.requests();
    if failure.is_some() {
        assert_eq!(sent.remove(2)["model"], "small");
    }
    assert_eq!(sent.len(), 3);
    assert!(sent.iter().all(|r| r["model"] == "fixture"));
    assert!(sent[2].to_string().contains("Context limit reached"));
    assert!(sent[2].to_string().contains("current question"));
    assert!(
        !sent[2]
            .to_string()
            .contains("Summarize the accepted history")
    );
}

#[test]
fn a_person_can_ask_for_a_summary_of_a_short_conversation() {
    for format in [Format::Messages, Format::Responses] {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("work")).unwrap();
        let replies = ["noted", "private handoff", "final answer", "last answer"];
        let server = Gateway::new(replies.map(|s| reply(format, s)).into());
        let mut rpc = Rpc::open(root.path(), &server, format);
        rpc.prompt("old inventory");
        rpc.until("done");
        rpc.send(json!({"type":"compact","id":2,"focus":"Keep the plum count."}));
        rpc.until("compact_planned");
        // Nothing is sent until the next message needs an answer.
        assert_eq!(server.requests().len(), 1);
        rpc.send(json!({"type":"prompt","id":3,"text":"current question"}));
        rpc.until("accepted");
        rpc.until("shortened");
        assert_eq!(rpc.until("done")["answer"], "final answer");
        // One request asks for one summary.
        rpc.send(json!({"type":"prompt","id":4,"text":"and then"}));
        rpc.until("accepted");
        rpc.until("done");
        rpc.finish(0);
        let sent: Vec<_> = server.requests().iter().map(|r| r.to_string()).collect();
        assert_eq!(sent.len(), 4);
        assert!(sent[1].contains("old inventory") && sent[1].contains("Keep the plum count."));
        assert!(sent[2].contains("private handoff") && sent[2].contains("current question"));
        assert!(!sent[2].contains("old inventory"));
        assert!(sent[3].contains("final answer"));
    }
}

#[test]
fn asking_for_a_summary_of_nothing_changes_nothing() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("work")).unwrap();
    let server = Gateway::new(vec![reply(Format::Responses, "noted")]);
    let mut rpc = Rpc::open(root.path(), &server, Format::Responses);
    rpc.send(json!({"type":"compact","id":2}));
    rpc.until("compact_planned");
    rpc.prompt("first question");
    rpc.until("done");
    rpc.finish(0);
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn a_summary_the_person_wrote_replaces_the_one_they_asked_for() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("work")).unwrap();
    let format = Format::Responses;
    let server = Gateway::new(["noted", "final answer"].map(|s| reply(format, s)).into());
    let mut rpc = Rpc::open(root.path(), &server, format);
    rpc.prompt("old inventory");
    rpc.until("done");
    rpc.send(json!({"type":"compact","id":2}));
    rpc.until("compact_planned");
    rpc.send(json!({"type":"shorten","id":3,"words":"Seven plums are left."}));
    rpc.until("shortened");
    rpc.send(json!({"type":"prompt","id":4,"text":"current question"}));
    rpc.until("accepted");
    assert_eq!(rpc.until("done")["answer"], "final answer");
    rpc.finish(0);
    let sent = server.requests();
    assert_eq!(sent.len(), 2);
    assert!(sent[1].to_string().contains("Seven plums are left."));
}

#[test]
fn a_summary_that_was_stopped_is_not_made_at_a_later_message() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("work")).unwrap();
    let format = Format::Responses;
    let (asked, summary) = std::sync::mpsc::channel();
    let (stopped, release) = std::sync::mpsc::channel::<()>();
    let mut count = 0;
    let server = Gateway::observed(
        ["noted", "final answer"].map(|s| reply(format, s)).into(),
        move |_| {
            count += 1;
            if count == 2 {
                asked.send(()).unwrap();
                let _ = release.recv();
            }
            count != 2
        },
    );
    let mut rpc = Rpc::open(root.path(), &server, format);
    rpc.prompt("old inventory");
    rpc.until("done");
    rpc.send(json!({"type":"compact","id":2}));
    rpc.until("compact_planned");
    rpc.send(json!({"type":"prompt","id":4,"text":"current question"}));
    let run = rpc.until("accepted")["run"].clone();
    let wait = std::time::Duration::from_secs(15);
    summary.recv_timeout(wait).unwrap();
    rpc.send(json!({"type":"stop","id":5,"run":run}));
    rpc.until("stopped");
    stopped.send(()).unwrap();
    rpc.send(json!({"type":"prompt","id":6,"text":"another question"}));
    rpc.until("accepted");
    assert_eq!(rpc.until("done")["answer"], "final answer");
    rpc.finish(0);
    let sent = server.requests();
    assert_eq!(sent.len(), 3);
    assert!(sent[2].to_string().contains("old inventory"));
}
