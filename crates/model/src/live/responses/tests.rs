// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0

use super::*;
use psyche_types::{Affinity, ConversationItem, Lane, Request, Role, Usage};

const CALL: &str = r#"{"type":"function_call","id":"fc","call_id":"invoke","name":"open","arguments":"{ \"b\":2, \"a\":1 }"}"#;

fn complete(output: &str) -> Result<Vec<Piece>, ModelError> {
    Responses::new("configured".into()).event(&format!(
        r#"{{"type":"response.completed","response":{{"output":[{output}]}}}}"#
    ))
}

fn replay(raw: &str) -> Piece {
    Piece::Block(Block::Opaque {
        provider: Format::Responses.name().into(),
        model: "configured".into(),
        raw: Json(raw.into()),
    })
}

#[test]
fn previews_never_create_final_blocks_or_calls() {
    let mut decoder = Responses::new("configured".into());
    for raw in [
        r#"{"type":"response.audio.delta","delta":{"bytes":[1]}}"#,
        r#"{"type":"response.function_call_arguments.delta","delta":"{"}"#,
        r#"{"type":"response.function_call_arguments.done","arguments":"{}"}"#,
        &format!(r#"{{"type":"response.output_item.done","item":{CALL}}}"#),
    ] {
        assert_eq!(decoder.event(raw), Ok(vec![]));
    }
    for kind in ["output_text", "refusal"] {
        assert_eq!(
            decoder.event(&format!(
                r#"{{"type":"response.{kind}.delta","delta":"preview"}}"#
            )),
            Ok(vec![Piece::Text("preview".into())])
        );
    }
    let message = r#"{"type":"message","role":"assistant","content":[{"type":"output_text","text":"final"}]}"#;
    assert_eq!(
        decoder.event(&format!(
            r#"{{"type":"response.completed","response":{{"output":[{message}]}}}}"#
        )),
        Ok(vec![
            replay(message),
            Piece::Usage(Usage::default()),
            Piece::End(Stop::Done),
        ])
    );
}

#[test]
fn encrypted_reasoning_messages_and_call_replay_once_in_order() {
    let thinking = r#"{ "type":"reasoning", "encrypted_content":"a\u003db","summary":[] }"#;
    let message = r#"{"phase":"commentary","type":"message","role":"assistant","content":[{"type":"output_text","text":"a"},{"type":"output_text","text":"b"}]}"#;
    let final_text = r#"{"type":"message","id":"msg","role":"assistant","content":[{"type":"output_text","text":"c"}]}"#;
    let event = format!(
        r#"{{"type":"response.completed","response":{{
            "model":"actual","account":"gateway",
            "usage":{{"input_tokens":20,"input_tokens_details":{{"cached_tokens":6,"cache_write_tokens":3}}}},
            "output":[{thinking},{message},{CALL},{final_text}]
        }}}}"#
    );
    let pieces = Responses::new("configured".into()).event(&event).unwrap();
    assert_eq!(
        pieces,
        vec![
            replay(thinking),
            replay(message),
            Piece::Block(Block::Call {
                item_id: Some("fc".into()),
                id: "invoke".into(),
                tool: "open".into(),
                args: Json(r#"{ "b":2, "a":1 }"#.into()),
            }),
            replay(final_text),
            Piece::Usage(Usage {
                input: Some(11),
                cache_read: Some(6),
                cache_write: Some(3),
                model: Some("actual".into()),
                account: Some("gateway".into()),
                ..Usage::default()
            }),
            Piece::End(Stop::Calls),
        ]
    );

    let blocks = pieces
        .into_iter()
        .filter_map(|piece| match piece {
            Piece::Block(block) => Some(block),
            _ => None,
        })
        .collect();
    let lane = Lane("test".into());
    let request = Request {
        model: "configured".into(),
        thinking: None,
        effort: String::new(),
        max_output: 100,
        affinity: Affinity::Lane(lane.clone()),
        lane,
        tools: vec![],
        shape: None,
        instructions: Default::default(),
        messages: vec![ConversationItem {
            role: Role::Assistant,
            blocks,
        }],
    };
    let wire = crate::wire::wire(&request, Format::Responses, "test").unwrap();
    let body = String::from_utf8(wire.bytes).unwrap();
    assert!(body.contains(thinking));
    let parsed: Value = serde_json::from_str(&body).unwrap();
    let expected: Value =
        serde_json::from_str(&format!("[{thinking},{message},{CALL},{final_text}]")).unwrap();
    assert_eq!(parsed["input"], expected);
}

fn over_limit(tail: Option<Value>) -> Result<Vec<Piece>, ModelError> {
    use serde_json::json;
    let mut output: Vec<_> = (0..257)
        .map(|i| json!({"type":"function_call", "call_id":i.to_string(), "name":"open", "arguments":"{}"}))
        .collect();
    output.extend(tail);
    let event = json!({
        "type": "response.completed",
        "response": {"output": output, "usage": {"output_tokens": 9}}
    });
    Responses::new("configured".into()).event(&event.to_string())
}

#[test]
fn over_limit_refusal_keeps_usage_and_withholds_calls() {
    let refusal = serde_json::json!({"type":"message", "role":"assistant",
        "content":[{"type":"refusal", "refusal":"no"}]});
    assert_eq!(
        over_limit(Some(refusal.clone())),
        Ok(vec![
            replay(&refusal.to_string()),
            Piece::Usage(Usage {
                output: Some(9),
                ..Usage::default()
            }),
            Piece::End(Stop::Refused),
        ])
    );
}

#[test]
fn over_limit_incomplete_item_keeps_usage_only() {
    let partial = serde_json::json!({"type":"message", "status":"incomplete"});
    assert_eq!(
        over_limit(Some(partial)),
        Ok(vec![
            Piece::Usage(Usage {
                output: Some(9),
                ..Usage::default()
            }),
            Piece::End(Stop::CutOff),
        ])
    );
}

#[test]
fn over_limit_plain_calls_are_retryable() {
    assert_eq!(over_limit(None), Err(ModelError::Later { after_ms: None }));
}

#[test]
fn refusal_withholds_earlier_call_and_its_replay() {
    let refusal =
        r#"{"type":"message","role":"assistant","content":[{"type":"refusal","refusal":"no"}]}"#;
    assert_eq!(
        complete(&format!("{CALL},{refusal}")),
        Ok(vec![
            replay(refusal),
            Piece::Usage(Usage::default()),
            Piece::End(Stop::Refused),
        ])
    );
}

#[test]
fn cutoffs_preserve_usage_only() {
    for kind in ["incomplete", "completed"] {
        let event = format!(
            r#"{{"type":"response.{kind}","response":{{"status":"incomplete","usage":{{"output_tokens":9}},"output":[{CALL}]}}}}"#
        );
        assert_eq!(
            Responses::new("configured".into()).event(&event),
            Ok(vec![
                Piece::Usage(Usage {
                    output: Some(9),
                    ..Usage::default()
                }),
                Piece::End(Stop::CutOff),
            ])
        );
    }
    let partial = r#"{"type":"function_call","status":"incomplete","arguments":"{"}"#;
    assert_eq!(
        complete(&format!("{CALL},{partial}")),
        Ok(vec![
            Piece::Usage(Usage::default()),
            Piece::End(Stop::CutOff)
        ])
    );
}

#[test]
fn failed_or_malformed_answer_cannot_release_an_earlier_call() {
    assert!(complete(&format!("{CALL},{CALL}")).is_err());
    for args in ["false", "[]", "{", "{} {}"] {
        let invalid =
            format!(r#"{{"type":"function_call","call_id":"x","name":"t","arguments":"{args}"}}"#);
        assert_eq!(
            complete(&format!("{CALL},{invalid}")),
            Err(ModelError::Later { after_ms: None })
        );
    }
    assert!(complete(&format!("{CALL},{{\"type\":\"function_call\"}}")).is_err());
    let failed = format!(
        r#"{{"type":"response.completed","response":{{"status":"failed","output":[{CALL}]}}}}"#
    );
    assert!(Responses::new("configured".into()).event(&failed).is_err());
}

#[test]
fn plain_input_requires_a_known_consistent_cached_count() {
    for (cached, plain) in [(Some(3), Some(4)), (None, None), (Some(8), None)] {
        let details = cached
            .map(|n| format!(r#""cached_tokens":{n}"#))
            .unwrap_or_default();
        let event = format!(
            r#"{{"type":"response.completed","response":{{"output":[],"usage":{{
                "input_tokens":7,"input_tokens_details":{{{details}}}
            }}}}}}"#
        );
        assert_eq!(
            Responses::new("configured".into()).event(&event),
            Ok(vec![
                Piece::Usage(Usage {
                    input: plain,
                    cache_read: cached,
                    ..Usage::default()
                }),
                Piece::End(Stop::Done),
            ])
        );
    }
}
