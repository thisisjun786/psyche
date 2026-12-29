// SPDX-License-Identifier: AGPL-3.0-only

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
    let wire = psyche_outlets::wire::wire(&request, Format::Responses, "test").unwrap();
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
    let broken_message = r#"{"type":"message","content":[null]}"#;
    assert!(matches!(
        complete(&format!("{CALL},{broken_message}")),
        Err(ModelError::MalformedStream(_))
    ));
    for args in ["false", "[]", "{", "{} {}"] {
        let invalid =
            format!(r#"{{"type":"function_call","call_id":"x","name":"t","arguments":"{args}"}}"#);
        assert_eq!(
            complete(&format!("{CALL},{invalid}")),
            Err(ModelError::MalformedStream(
                "Responses function arguments must be a complete JSON object."
            ))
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

#[test]
fn translated_calls_preserve_arguments_and_correlate_results_in_output_order() {
    let reasoning = r#"{"type":"reasoning","status":null}"#;
    let args = r#"{ "path":"a\u002eb", "n":1.20e3 }"#;
    let output = format!(
        r#"{reasoning},
        {{"type":"function_call","id":"toolu_1","name":"read","arguments":{args}}},
        {{"type":"thinking","status":null}},
        {{"type":"message","role":"assistant","content":null}},
        {{"type":"function_call","status":null,"call_id":"toolu_2","name":"read","arguments":"{{}}"}}"#
    );
    assert_eq!(
        complete(&output).unwrap(),
        vec![
            replay(reasoning),
            Piece::Block(Block::Call {
                id: "toolu_1".into(),
                item_id: None,
                tool: "read".into(),
                args: Json(args.into())
            }),
            Piece::Block(Block::Call {
                id: "toolu_2".into(),
                item_id: None,
                tool: "read".into(),
                args: Json("{}".into())
            }),
            Piece::Usage(Usage::default()),
            Piece::End(Stop::Calls)
        ]
    );
}

#[test]
fn object_arguments_and_single_ids_are_independent() {
    for item in [
        r#"{"type":"function_call","call_id":"c","name":"t","arguments":{}}"#,
        r#"{"type":"function_call","id":"c","name":"t","arguments":"{}"}"#,
    ] {
        assert!(matches!(&complete(item).unwrap()[..],
            [Piece::Block(Block::Call {id, args, ..}), _, Piece::End(Stop::Calls)]
            if id=="c" && args.0=="{}"));
    }
}

#[test]
fn conflicting_or_missing_call_fields_never_release_a_batch() {
    for fields in [
        r#""id":"invoke","arguments":"{}""#,
        r#""id":"fc2","call_id":"","arguments":"{}""#,
        r#""id":"fc2","call_id":1,"arguments":"{}""#,
        r#""id":"fc2","arguments":"{","arguments":{}"#,
        r#""id":"fc2","arguments":[]"#,
        r#""id":"fc2","arguments":null"#,
        r#""arguments":"{}""#,
    ] {
        assert!(
            complete(&format!(
                r#"{CALL},{{"type":"function_call","name":"read",{fields}}}"#
            ))
            .is_err()
        );
    }
}

#[test]
fn empty_incomplete_details_do_not_override_terminal_signals() {
    for details in [r#"{}"#, r#"{"reason":null}"#] {
        let body =
            format!(r#"{{"status":"completed","incomplete_details":{details},"output":[{CALL}]}}"#);
        let mut decoder = Responses::new("configured".into());
        assert_eq!(decoder.body(&body), complete(CALL));
        let event = format!(r#"{{"type":"response.incomplete","response":{body}}}"#);
        assert_eq!(
            decoder.event(&event),
            Ok(vec![
                Piece::Usage(Usage::default()),
                Piece::End(Stop::CutOff)
            ])
        );
    }
}

#[test]
fn translated_stop_signals_veto_even_complete_calls() {
    for (field, expected) in [
        (
            r#""incomplete_details":{"reason":"max_output_tokens"}"#,
            Stop::CutOff,
        ),
        (r#""finish_reason":"length""#, Stop::CutOff),
        (
            r#""incomplete_details":{"reason":"content_filter"}"#,
            Stop::Refused,
        ),
        (r#""incomplete_details":{"reason":"unknown"}"#, Stop::CutOff),
        (r#""finish_reason":"MAX_TOKENS""#, Stop::CutOff),
        (r#""stop_reason":"max_tokens""#, Stop::CutOff),
        (r#""finish_reason":"content_filter""#, Stop::Refused),
        (r#""stop_reason":"refusal""#, Stop::Refused),
    ] {
        let event = format!(
            r#"{{"type":"response.completed","response":{{{field},"usage":{{"output_tokens":241}},"output":[{CALL}]}}}}"#
        );
        assert_eq!(
            Responses::new("configured".into()).event(&event).unwrap(),
            vec![
                Piece::Usage(Usage {
                    output: Some(241),
                    ..Usage::default()
                }),
                Piece::End(expected)
            ]
        );
    }
}

#[test]
fn duplicate_call_diagnostic_contains_no_provider_text() {
    let call = CALL.replace("invoke", "sensitive-identifier");
    assert_eq!(
        complete(&format!("{call},{call}")),
        Err(ModelError::MalformedStream(
            "Responses repeated a function call ID."
        ))
    );
}

#[test]
fn empty_messages_must_not_hide_a_refusal_or_a_broken_item() {
    for item in [
        r#"{"type":"message","role":"assistant"}"#,
        r#"{"type":"message","role":"assistant","content":null,"refusal":"declined"}"#,
        r#"{"type":"message","role":"user","content":""}"#,
        r#"["reasoning",null,[]]"#,
    ] {
        let result = complete(&format!("{CALL},{item}"));
        assert!(!matches!(result, Ok(ref pieces) if pieces.last()==Some(&Piece::End(Stop::Calls))));
    }
}

#[test]
fn direct_body_must_confirm_completion_and_preserve_rejected_usage() {
    let mut decoder = Responses::new("configured".into());
    for metadata in [
        r#""status":"completed","stop_reason":{}"#,
        r#""status":"failed""#,
        r#""status":"completed","finish_reason":"error""#,
        r#""status":"completed","error":{"message":"private"}"#,
        r#""status":"in_progress""#,
        r#""object":"response""#,
    ] {
        let raw = format!(r#"{{{metadata},"output":[{CALL}],"usage":{{"output_tokens":14008}}}}"#);
        let error = decoder.body(&raw).unwrap_err();
        assert!(matches!(error, ModelError::MalformedStream(_)));
        assert!(responses_diagnostic(&error).is_some());
        assert_eq!(decoder.usage.output, Some(14008));
    }
    let raw = format!(r#"{{"status":"completed","finish_reason":"tool_calls","output":[{CALL}]}}"#);
    assert!(matches!(
        decoder.body(&raw).unwrap().as_slice(),
        [
            Piece::Block(Block::Call { .. }),
            Piece::Usage(_),
            Piece::End(Stop::Calls)
        ]
    ));
    assert_eq!(
        responses_diagnostic(&ModelError::MalformedStream(
            "Responses event is malformed. private"
        )),
        None
    );
    assert_eq!(responses_diagnostic(&ModelError::Fatal(EVENT.into())), None);
}

#[test]
fn item_previews_cannot_supply_missing_terminal_calls() {
    let mut decoder = Responses::new("configured".into());
    for _ in 0..2 {
        let preview = format!(r#"{{"type":"response.output_item.done","item":{CALL}}}"#);
        assert!(decoder.event(&preview).unwrap().is_empty());
    }
    let final_event = r#"{"type":"response.completed","response":{"finish_reason":"tool_calls","output":[],"usage":{"output_tokens":241}}}"#;
    assert!(matches!(
        decoder.event(final_event),
        Err(ModelError::MalformedStream(_))
    ));
    assert_eq!(decoder.usage.output, Some(241));
}
