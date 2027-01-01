// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psys_types::Stop;
use serde_json::json;
use tokio::net::TcpListener;

#[derive(Clone, Copy)]
enum AfterUsage {
    Continue,
    Cancel,
    PassDeadline,
}

pub(super) async fn run(format: Format, reply: String) -> Result<Stop, ModelError> {
    measured(format, reply, AfterUsage::Continue).await.0
}

async fn measured(
    format: Format,
    reply: String,
    after_usage: AfterUsage,
) -> (
    Result<Stop, ModelError>,
    Measurement,
    Wire,
    psys_types::Usage,
) {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut observed = psys_types::Usage::default();
    let socket = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let root = format!("http://{}", socket.local_addr().unwrap());
    let gateway = Gateway::connect(
        format,
        "same".into(),
        (&root, "fixture"),
        Recorder {
            witness: None,
            clock: Arc::new(Ticks(AtomicU64::new(10))),
            emit: Arc::new(move |m| tx.send(m).unwrap()),
        },
    )
    .unwrap();
    let wire = gateway.wire(&request()).unwrap();
    let cancel = Cancel::default();
    let server = async move {
        let (mut stream, _) = broken::receive(&socket).await;
        stream.write_all(reply.as_bytes()).await.unwrap();
    };
    let client = async {
        let mut s = gateway.send(&wire, &cancel).await?;
        while let Some(piece) = s.next().await {
            match piece? {
                Piece::Usage(usage) => {
                    observed = usage;
                    match after_usage {
                        AfterUsage::Continue => {}
                        AfterUsage::Cancel => cancel.cancel(),
                        AfterUsage::PassDeadline => {
                            tokio::time::pause();
                            tokio::time::advance(MAX_ATTEMPT + Duration::from_secs(1)).await;
                            tokio::time::resume();
                        }
                    }
                }
                Piece::End(stop) => return Ok(stop),
                Piece::Block(psys_types::Block::Call { .. }) => {
                    panic!("refused call escaped")
                }
                _ => {}
            }
        }
        panic!("stream did not report a reason")
    };
    let result = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(biased;server,client).1
    })
    .await
    .unwrap();
    (result, rx.try_recv().unwrap(), wire, observed)
}

#[tokio::test]
async fn too_long_messages_keep_input_without_charging_it() {
    too_long(Format::Messages, AfterUsage::Continue).await;
}

#[tokio::test]
async fn too_long_responses_keep_input_without_charging_it() {
    too_long(Format::Responses, AfterUsage::Continue).await;
}

#[tokio::test]
async fn reported_refusal_survives_deadline_before_error_is_read() {
    for format in [Format::Messages, Format::Responses] {
        too_long(format, AfterUsage::PassDeadline).await;
    }
}

async fn too_long(format: Format, after_usage: AfterUsage) {
    let usage = match format {
        Format::Messages => {
            json!({"input_tokens":1920000,"cache_read_input_tokens":0,"cache_creation_input_tokens":0})
        }
        Format::Responses => {
            json!({"input_tokens":1920000,"input_tokens_details":{"cached_tokens":0}})
        }
    };
    let error = json!({"code":"context_length_exceeded"});
    let event = match format {
        Format::Messages => json!({"type":"error","error":error,"usage":usage}),
        Format::Responses => {
            json!({"type":"response.failed","response":{"error":error,"usage":usage}})
        }
    };
    for response in [
        reply(400, &json!({"error":error,"usage":usage}).to_string()),
        reply(200, &format!("data: {event}\n\n")),
    ] {
        let (result, measurement, wire, observed) = measured(format, response, after_usage).await;
        assert_eq!(result, Err(ModelError::TooLong));
        assert_eq!(measurement.usage.input, Some(1920000));
        assert_eq!(observed.input, Some(1920000));
        assert!(measurement.rejected);
        let receipt = measurement.receipt((1, 1), &wire, None, None);
        assert!(receipt.rejected);
        assert_eq!(receipt.plain, Some(1920000));
        assert_eq!(psys_outlets::usage::total(&receipt), None);
    }
}

#[tokio::test]
async fn a_refusal_after_output_is_not_a_rejected_request() {
    let error = r#"data: {"type":"response.failed","response":{"error":{"code":"content_policy_violation"}}}"#;
    let text = r#"data: {"type":"response.output_text.delta","delta":"partial"}"#;
    for (prefix, rejected) in [("", true), (text, false)] {
        let body = reply(200, &format!("{prefix}\n\n{error}\n\n"));
        let (result, measurement, _, _) =
            measured(Format::Responses, body, AfterUsage::Continue).await;
        assert!(matches!(result, Err(ModelError::Refused(_))));
        assert_eq!(measurement.rejected, rejected);
    }
}

#[tokio::test]
async fn cancelled_after_usage_is_not_rejected() {
    let (result, measurement, wire, _) = measured(
        Format::Messages,
        super::recovery::START.into(),
        AfterUsage::Cancel,
    )
    .await;
    assert_eq!(result, Err(ModelError::Cancelled));
    assert_eq!(measurement.usage.input, Some(7));
    assert!(!measurement.rejected);
    assert!(!measurement.receipt((1, 1), &wire, None, None).rejected);
}

fn reply(status: u16, body: &str) -> String {
    format!(
        "HTTP/1.0 {status} scripted\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

#[tokio::test]
async fn escaped_failure_event_prevents_a_later_completion() {
    let failed =
        r#"data: {"type":"response\u002efailed","response":{"error":{"code":"server_error"}}}"#;
    let done = r#"data: {"type":"response.completed","response":{"output":[]}}"#;
    let body = reply(200, &format!("{failed}\n\n{done}\n\n"));
    assert_eq!(run(Format::Responses, body).await, Err(later()));
}

fn json_reply(body: &str) -> String {
    format!(
        "HTTP/1.0 200 OK\r\nContent-Type: Application/JSON; charset=utf-8\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

#[tokio::test]
async fn direct_json_responses_keep_output_and_usage() {
    let body = json!({
        "status":"completed", "model":"served", "error":null,
        "output":[{"type":"message","content":[{"type":"output_text","text":"hello"}]}],
        "usage":{"input_tokens":9,"input_tokens_details":{"cached_tokens":2},"output_tokens":3}
    });
    let reply = json_reply(&body.to_string());
    let (result, measurement, _, observed) =
        measured(Format::Responses, reply.clone(), AfterUsage::Continue).await;
    assert_eq!(result, Ok(Stop::Done));
    assert!(measurement.first_piece.is_some());
    assert_eq!(measurement.usage, observed);
    assert_eq!(observed.model.as_deref(), Some("served"));
    assert_eq!(observed.input, Some(7));
    assert_eq!(observed.cache_read, Some(2));
    assert_eq!(observed.output, Some(3));
    assert_eq!(run(Format::Messages, reply).await, Err(later()));
}

#[tokio::test]
async fn direct_json_errors_preserve_classification_and_cancellation() {
    let body = json!({
        "error":{"code":"context_length_exceeded"},
        "usage":{"input_tokens":9,"input_tokens_details":{"cached_tokens":2}}
    });
    for (action, expected) in [
        (AfterUsage::Continue, ModelError::TooLong),
        (AfterUsage::Cancel, ModelError::Cancelled),
    ] {
        let (result, measurement, _, observed) =
            measured(Format::Responses, json_reply(&body.to_string()), action).await;
        assert_eq!(result, Err(expected));
        assert_eq!(measurement.rejected, matches!(action, AfterUsage::Continue));
        assert_eq!(measurement.usage, observed);
        assert_eq!(observed.input, Some(7));
    }
}

#[tokio::test]
async fn malformed_stream_events_do_not_expose_provider_data() {
    for format in [Format::Messages, Format::Responses] {
        for raw in [
            r#"{"private":"payload""#,
            r#"{"type":42,"private":"payload"}"#,
            r#"{"type":"error","error":["payload"]}"#,
            r#"{"type":"response.failed","response":null}"#,
            r#"{"type":"error","error":{}}"#,
            "[DONE]",
        ] {
            let error = run(format, reply(200, &format!("data: {raw}\n\n")))
                .await
                .unwrap_err();
            assert!(matches!(error, ModelError::MalformedStream(_)));
            assert!(!format!("{error:?}").contains("payload"));
        }
    }
}

#[tokio::test]
async fn direct_json_requires_one_complete_terminal_body_before_releasing_calls() {
    let output = json!([
        {"type":"function_call","call_id":"1","name":"read","arguments":"{}"}
    ]);
    let body = json!({"status":"completed","output":output}).to_string();
    for invalid in [
        body[..body.len() - 1].to_owned(),
        format!("{body} junk"),
        body.replace("completed", "in_progress"),
        json!({"output":output}).to_string(),
    ] {
        assert!(matches!(
            run(Format::Responses, json_reply(&invalid)).await,
            Err(ModelError::MalformedStream(_))
        ));
    }
}

#[tokio::test]
async fn direct_json_counts_trailing_whitespace_toward_the_body_limit() {
    let mut body = r#"{"status":"completed","output":[{"type":"message","content":[{"type":"output_text","text":"ok"}]}]}"#.to_owned();
    body.extend(std::iter::repeat_n(' ', 16 * 1024 * 1024 - body.len()));
    assert_eq!(
        run(Format::Responses, json_reply(&body)).await,
        Ok(Stop::Done)
    );
    body.push(' ');
    assert_eq!(
        run(Format::Responses, json_reply(&body)).await,
        Err(later())
    );
}

#[tokio::test]
async fn bad_request_content_and_model_name_are_repeatable_refusals() {
    for format in [Format::Messages, Format::Responses] {
        for (status, error) in [
            (
                400,
                json!({"type":"invalid_request_error","message":"Malformed messages"}),
            ),
            (404, json!({"code":"model_not_found"})),
            (
                404,
                json!({"type":"not_found_error","message":"model: missing"}),
            ),
            (400, json!({"code":"content_policy_violation"})),
        ] {
            let body = json!({"error":error}).to_string();
            let result = run(format, reply(status, &body)).await;
            assert!(
                matches!(result, Err(ModelError::Refused(_))),
                "{format:?} {error}: {result:?}"
            );
        }
    }
}

#[tokio::test]
async fn login_unknown_account_and_ambiguous_failures_are_fatal() {
    for format in [Format::Messages, Format::Responses] {
        for (status, error) in [
            (401, json!({"type":"authentication_error"})),
            (
                404,
                json!({"type":"not_found_error","message":"account not found"}),
            ),
            (403, json!({"type":"permission_error"})),
            (503, json!({"code":"account_not_found"})),
            (401, json!({"code":"gateway_unavailable"})),
            (
                400,
                json!({"type":"invalid_request_error","message":"no such account"}),
            ),
            (400, json!({"code":"unrecognized"})),
            (404, json!({"type":"not_found_error"})),
        ] {
            let body = json!({"error":error}).to_string();
            let result = run(format, reply(status, &body)).await;
            assert!(
                matches!(result, Err(ModelError::Fatal(_))),
                "{format:?} {error}: {result:?}"
            );
        }
    }
}

#[tokio::test]
async fn temporary_gateway_and_account_shortages_allow_retry() {
    for format in [Format::Messages, Format::Responses] {
        for error in [
            json!({"code":"no_available_accounts"}),
            json!({"type":"gateway_unavailable"}),
            json!({"type":"invalid_request_error","message":"Gateway unavailable"}),
            json!({"message":"No available accounts"}),
        ] {
            let body = json!({"error":error}).to_string();
            assert_eq!(run(format, reply(503, &body)).await, Err(later()));
            let event = format!("data: {{\"type\":\"error\",\"error\":{error}}}\n\n");
            assert_eq!(run(format, reply(200, &event)).await, Err(later()));
        }
    }
}

#[tokio::test]
async fn stream_errors_and_stop_reasons_keep_their_distinct_meanings() {
    for format in [Format::Messages, Format::Responses] {
        for code in [
            "context_length_exceeded",
            "server_error",
            "invalid_model",
            "account_not_found",
            "unknown",
        ] {
            let event = match format {
                Format::Messages => json!({"type":"error","error":{"type":code}}),
                Format::Responses => {
                    json!({"type":"response.failed","response":{"error":{"code":code}}})
                }
            };
            let result = run(format, reply(200, &format!("data: {event}\n\n"))).await;
            match code {
                "context_length_exceeded" => assert_eq!(result, Err(ModelError::TooLong)),
                "server_error" => assert_eq!(result, Err(later())),
                "invalid_model" => assert!(matches!(result, Err(ModelError::Refused(_)))),
                _ => assert!(matches!(result, Err(ModelError::Fatal(_)))),
            }
        }
        let body = match format {
            Format::Messages => concat!(
                "data: {\"type\":\"message_start\",\"message\":{}}\n\n",
                "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"refusal\"}}\n\n",
                "data: {\"type\":\"message_stop\"}\n\n"
            ),
            Format::Responses => {
                "data: {\"type\":\"response.completed\",\"response\":{\"output\":[{\"type\":\"message\",\"content\":[{\"type\":\"refusal\",\"refusal\":\"no\"}]}]}}\n\n"
            }
        };
        assert_eq!(run(format, reply(200, body)).await, Ok(Stop::Refused));
    }
}

const EFFORT_REFUSED: &str = r##"{"error":{"type":"invalid_request_error","message":"Remote [omitted]: ChatGPT: [ReasoningEffortParam] [reasoning.effort] [invalid_enum_value] Invalid value: 'impossible'. Supported values are: 'none', 'minimal', 'low', 'medium', 'high', 'xhigh', and 'max'. (HTTP 400, invalid_request_error) (HTTP 400)","param":null,"code":null}}"##;

// Captured validation responses with endpoint and request identifiers removed.
#[tokio::test]
async fn schema_and_parameter_errors_spend_a_request_attempt() {
    let bodies = [
        r##"{"error":{"type":"invalid_request_error","message":"Remote [omitted]: ChatGPT: Invalid schema for response_format 'reply': In context=('properties', 'facts', 'items'), 'required' is required to be supplied and to be an array including every key in properties. Missing 'how'. (HTTP 400, invalid_json_schema) (HTTP 400)","param":"text.format.schema","code":"invalid_json_schema"}}"##,
        r##"{"error":{"type":"invalid_request_error","message":"Remote [omitted]: Claude Code: the JSON schema can't be used: \"urn:answer.json#\" is not valid against metaschema: jsonschema validation failed with '[omitted]'\n- at '/type': 'anyOf' failed\n  - at '/type': value must be one of 'array', 'boolean', 'integer', 'null', 'number', 'object', 'string'\n  - at '/type': got string, want array (HTTP 400, invalid_request_error)"},"type":"error"}"##,
        EFFORT_REFUSED,
        r#"{"error":{"code":"invalid_json_schema"}}"#,
        r#"{"error":{"code":"invalid_enum_value"}}"#,
        r#"{"error":{"code":"missing_required_parameter"}}"#,
        r#"{"error":{"type":"invalid_request_error","code":"provider_specific_validation"}}"#,
    ];
    for format in [Format::Responses, Format::Messages] {
        for body in bodies {
            let reason = if body == EFFORT_REFUSED {
                crate::live::failure::THINKING
            } else {
                "Invalid model input"
            };
            assert_eq!(
                run(format, reply(400, body)).await,
                Err(ModelError::Refused(reason.into())),
                "{format:?} {body}"
            );
        }
    }
}

#[tokio::test]
async fn specific_failures_override_the_generic_invalid_request_type() {
    for format in [Format::Messages, Format::Responses] {
        for (code, expected) in [
            ("context_length_exceeded", ModelError::TooLong),
            ("prompt_too_long", ModelError::TooLong),
            ("no_available_accounts", later()),
            ("server_error", later()),
            (
                "invalid_api_key",
                ModelError::Fatal("Model access unavailable".into()),
            ),
        ] {
            let body = json!({"error":{"type":"invalid_request_error","code":code}}).to_string();
            assert_eq!(
                run(format, reply(400, &body)).await,
                Err(expected),
                "{format:?} {code}"
            );
        }
        let body = r#"{"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: 12 > 10"}}"#;
        assert_eq!(
            run(format, reply(400, body)).await,
            Err(ModelError::TooLong)
        );
    }
}

#[test]
fn a_gateway_explains_only_its_own_fixed_texts() {
    let gateway = Gateway::connect(
        Format::Responses,
        "same".into(),
        ("http://127.0.0.1:9", "fixture"),
        Recorder {
            witness: None,
            clock: Arc::new(Ticks(AtomicU64::new(10))),
            emit: Arc::new(|_| {}),
        },
    )
    .unwrap();
    let full = "Every configured subscription sign-in has reached its limit.";
    let known = gateway
        .diagnostic(&ModelError::Fatal(format!(
            "{full} First reset: 2027-01-15T08:00:00Z"
        )))
        .unwrap();
    assert_eq!(known.text, full);
    assert_eq!(known.resumes, Some(At(1_800_000_000_000)));

    let known = "Responses event is malformed.";
    let broken = gateway
        .diagnostic(&ModelError::MalformedStream(known))
        .unwrap();
    assert_eq!((broken.text, broken.resumes), (known, None));

    for unknown in [
        ModelError::Fatal("raw provider text".into()),
        ModelError::MalformedStream("raw provider text"),
        ModelError::Cancelled,
    ] {
        assert_eq!(gateway.diagnostic(&unknown), None);
    }
}
