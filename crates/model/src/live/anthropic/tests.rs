// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psys_types::Usage;
use serde_json::json;

const START: &str = r#"{"type":"message_start","message":{"model":"actual","usage":{"input_tokens":8,"cache_read_input_tokens":0,"output_tokens":1}}}"#;
const CALL: &str = r#"{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"a","name":"lookup","input":{}}}"#;
const CLOSE: &str = r#"{"type":"content_block_stop","index":0}"#;
const CALLS: &str = r#"{"type":"message_delta","delta":{"stop_reason":"tool_use"}}"#;
const STOP: &str = r#"{"type":"message_stop"}"#;

fn started() -> Anthropic {
    let mut answer = Anthropic::new("configured".into());
    answer.event(START).unwrap();
    answer
}

fn fragment(answer: &mut Anthropic, text: &str) {
    let event = json!({"type":"content_block_delta","index":0,
        "delta":{"type":"input_json_delta","partial_json":text}});
    assert!(answer.event(&event.to_string()).unwrap().is_empty());
}

#[test]
fn preview_is_separate_from_final_text_and_usage_is_cumulative() {
    let mut a = started();
    let first =
        r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":"a"}}"#;
    assert_eq!(a.event(first).unwrap(), [Piece::Text("a".into())]);
    let delta =
        r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"b"}}"#;
    assert_eq!(a.event(delta).unwrap(), [Piece::Text("b".into())]);
    assert!(a.event(CLOSE).unwrap().is_empty());
    let done = r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":4}}"#;
    assert_eq!(
        a.event(done).unwrap(),
        [Piece::Usage(Usage {
            route: None,
            input: Some(8),
            cache_read: Some(0),
            cache_write: None,
            output: Some(4),
            model: Some("actual".into()),
            account: None,
            failure: None,
        })]
    );
    assert_eq!(
        a.event(STOP).unwrap(),
        [
            Piece::Block(Block::Text("ab".into())),
            Piece::End(Stop::Done)
        ]
    );
}

#[test]
fn calls_wait_for_message_stop_and_keep_argument_bytes() {
    let mut a = started();
    a.event(CALL).unwrap();
    fragment(&mut a, r#"{ "z":1.00,"a":"\u"#);
    fragment(&mut a, r#"0041" }"#);
    assert!(a.event(CLOSE).unwrap().is_empty());
    assert!(a.event(CALLS).unwrap().is_empty());
    assert_eq!(
        a.event(STOP).unwrap(),
        [
            Piece::Block(Block::Call {
                item_id: None,
                id: "a".into(),
                tool: "lookup".into(),
                args: Json(r#"{ "z":1.00,"a":"\u0041" }"#.into()),
            }),
            Piece::End(Stop::Calls),
        ]
    );
    assert!(a.event(STOP).is_err());
}

#[test]
fn a_call_with_only_blank_fragments_keeps_its_initial_arguments() {
    for (initial, fragments) in [
        ("{}", &[""][..]),
        ("{}", &["", ""]),
        ("{}", &[" ", "\n"]),
        (r#"{"path":"."}"#, &[""]),
    ] {
        let mut a = started();
        let call = CALL.replace(r#""input":{}"#, &format!(r#""input":{initial}"#));
        a.event(&call).unwrap();
        for text in fragments {
            fragment(&mut a, text);
        }
        a.event(CLOSE).unwrap();
        a.event(CALLS).unwrap();
        assert_eq!(
            a.event(STOP).unwrap(),
            [
                Piece::Block(Block::Call {
                    item_id: None,
                    id: "a".into(),
                    tool: "lookup".into(),
                    args: Json(initial.into()),
                }),
                Piece::End(Stop::Calls),
            ]
        );
    }
}

#[test]
fn signed_and_redacted_blocks_keep_order_and_configured_model() {
    let mut a = started();
    for raw in [
        r#"{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","extra":true}}"#,
        r#"{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"idea"}}"#,
        r#"{"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig"}}"#,
        r#"{"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"2"}}"#,
        CLOSE,
        r#"{"type":"content_block_start","index":1,"content_block":{"type":"redacted_thinking", "data":"opaque"}}"#,
        r#"{"type":"content_block_stop","index":1}"#,
        r#"{"type":"message_delta","delta":{"stop_reason":"stop_sequence"}}"#,
    ] {
        assert!(a.event(raw).unwrap().is_empty());
    }
    let pieces = a.event(STOP).unwrap();
    let [
        Piece::Block(Block::Opaque {
            model,
            provider,
            raw,
        }),
        redacted,
        Piece::End(Stop::Done),
    ] = pieces.as_slice()
    else {
        panic!("{pieces:?}")
    };
    assert_eq!(model, "configured");
    assert_eq!(provider, Format::Messages.name());
    assert_eq!(
        serde_json::from_str::<Value>(&raw.0).unwrap(),
        json!({"type":"thinking","thinking":"idea","signature":"sig2","extra":true})
    );
    assert_eq!(
        redacted,
        &Piece::Block(Block::Opaque {
            model: "configured".into(),
            provider: Format::Messages.name().into(),
            raw: Json(r#"{"type":"redacted_thinking", "data":"opaque"}"#.into()),
        })
    );
}

#[test]
fn refusal_and_cutoff_discard_truncated_calls() {
    for (reason, end) in [("refusal", Stop::Refused), ("max_tokens", Stop::CutOff)] {
        let mut a = started();
        a.event(CALL).unwrap();
        fragment(&mut a, "{");
        a.event(CLOSE).unwrap();
        let event = json!({"type":"message_delta","delta":{"stop_reason":reason}});
        a.event(&event.to_string()).unwrap();
        assert_eq!(a.event(STOP).unwrap(), [Piece::End(end)]);
    }
}

#[test]
fn invalid_arguments_or_bad_sequence_cannot_commit_calls() {
    for args in ["[1]", "{", "{}{}", r#"{"path":"#] {
        let mut a = started();
        a.event(CALL).unwrap();
        fragment(&mut a, args);
        a.event(CLOSE).unwrap();
        a.event(CALLS).unwrap();
        assert!(matches!(a.event(STOP), Err(ModelError::MalformedStream(_))));
    }
    for bad in [
        CALL,
        CALLS,
        STOP,
        "{",
        r#"{"type":"content_block_stop","index":1}"#,
    ] {
        let mut a = started();
        a.event(CALL).unwrap();
        assert!(matches!(a.event(bad), Err(ModelError::MalformedStream(_))));
        assert!(a.event(CLOSE).is_err());
        assert!(a.event(CALLS).is_err());
        assert!(a.event(STOP).is_err());
    }
}

#[test]
fn usage_tracks_account_and_rejects_malformed_counts() {
    let mut a = started();
    let update = r#"{"type":"message_delta","delta":{},"usage":{"account":"acct","cache_creation_input_tokens":3}}"#;
    assert_eq!(
        a.event(update).unwrap(),
        [Piece::Usage(Usage {
            route: None,
            input: Some(8),
            cache_read: Some(0),
            cache_write: Some(3),
            output: Some(1),
            model: Some("actual".into()),
            account: Some("acct".into()),
            failure: None,
        })]
    );
    let invalid = r#"{"type":"message_delta","delta":{},"usage":{"output_tokens":-1}}"#;
    assert!(a.event(invalid).is_err());
    assert!(a.event(STOP).is_err());
}
