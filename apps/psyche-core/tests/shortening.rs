// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
mod support;

use psyche_types::Format;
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
