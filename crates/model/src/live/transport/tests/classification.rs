// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use super::*;
use psyche_types::Stop;
use serde_json::json;
use tokio::net::TcpListener;

async fn run(format: Format, reply: Option<String>) -> Result<Stop, ModelError> {
    let socket = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let root = format!("http://{}", socket.local_addr().unwrap());
    let gateway = Gateway::connect(
        format,
        "same".into(),
        (&root, "fixture"),
        Recorder {
            clock: Arc::new(Ticks(AtomicU64::new(10))),
            emit: Arc::new(|_| {}),
        },
    )
    .unwrap();
    let wire = gateway.wire(&request()).unwrap();
    let cancel = Cancel::default();
    let server = async move {
        if let Some(reply) = reply {
            let (mut stream, _) = broken::receive(&socket).await;
            stream.write_all(reply.as_bytes()).await.unwrap();
        } else {
            drop(socket)
        }
    };
    let client = async {
        let mut s = gateway.send(&wire, &cancel).await?;
        while let Some(piece) = s.next().await {
            match piece? {
                Piece::End(stop) => return Ok(stop),
                Piece::Block(psyche_types::Block::Call { .. }) => {
                    panic!("refused call escaped")
                }
                _ => {}
            }
        }
        panic!("stream did not report a reason")
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(biased;server,client).1
    })
    .await
    .unwrap()
}

fn reply(status: u16, body: &str) -> String {
    format!(
        "HTTP/1.0 {status} scripted\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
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
            let result = run(format, Some(reply(status, &body))).await;
            assert!(
                matches!(result, Err(ModelError::Refused(_))),
                "{format:?} {error}: {result:?}"
            );
        }
    }
}

#[tokio::test]
async fn login_missing_account_offline_and_ambiguous_do_not_count_against_the_source() {
    for format in [Format::Messages, Format::Responses] {
        for (status, error) in [
            (401, json!({"type":"authentication_error"})),
            (
                404,
                json!({"type":"not_found_error","message":"account not found"}),
            ),
            (503, json!({"code":"no_available_accounts"})),
            (
                400,
                json!({"type":"invalid_request_error","message":"no such account"}),
            ),
            (400, json!({"code":"unrecognized"})),
            (404, json!({"type":"not_found_error"})),
        ] {
            let body = json!({"error":error}).to_string();
            let result = run(format, Some(reply(status, &body))).await;
            assert!(
                matches!(result, Err(ModelError::Fatal(_))),
                "{format:?} {error}: {result:?}"
            );
        }
        assert!(matches!(run(format, None).await, Err(ModelError::Fatal(_))));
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
            let result = run(format, Some(reply(200, &format!("data: {event}\n\n")))).await;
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
        assert_eq!(run(format, Some(reply(200, body))).await, Ok(Stop::Refused));
    }
}
