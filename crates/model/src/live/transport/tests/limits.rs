// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psyche_types::{Block, Stop};
use serde_json::json;
use tokio::net::TcpListener;

#[test]
fn unterminated_line_is_retryable() {
    let mut frames = Frames::default();
    frames.feed(&vec![b'x'; 16 * 1024 * 1024]).unwrap();
    assert_eq!(frames.feed(b"x"), Err(later()));
}

#[test]
fn endless_comments_count_towards_the_body_limit() {
    let mut frames = Frames::default();
    let line = format!(":{}\n", "x".repeat(1024 * 1024 - 2));
    for _ in 0..64 {
        frames.feed(line.as_bytes()).unwrap();
    }
    assert_eq!(frames.feed(b":"), Err(later()));
}

#[tokio::test]
async fn retry_after_is_bounded() {
    for value in [
        "301",
        "18446744073709551616",
        "Fri, 31 Dec 9999 23:59:59 GMT",
    ] {
        let reply = format!("HTTP/1.0 429 Busy\r\nRetry-After: {value}\r\n\r\n{{}}");
        assert_eq!(
            classification::run(Format::Messages, reply).await,
            Err(ModelError::Later {
                after_ms: Some(300_000)
            })
        );
    }
}

fn calls(format: Format, count: usize) -> String {
    match format {
        Format::Messages => {
            let mut body = recovery::START.to_owned();
            for index in 0..count {
                let start = json!({"type":"content_block_start","index":index,"content_block":{"type":"tool_use","id":index.to_string(),"name":"read","input":{}}});
                let end = json!({"type":"content_block_stop","index":index});
                body.push_str(&format!("data: {start}\n\ndata: {end}\n\n"));
            }
            body + "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"}}\n\ndata: {\"type\":\"message_stop\"}\n\n"
        }
        Format::Responses => {
            let output: Vec<_> = (0..count).map(|i| json!({"type":"function_call","call_id":i.to_string(),"name":"read","arguments":"{}"})).collect();
            let event = json!({"type":"response.completed","response":{"output":output,"usage":{"input_tokens":7}}});
            format!("HTTP/1.0 200 OK\r\n\r\ndata: {event}\n\n")
        }
    }
}

async fn check_calls(format: Format) {
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let root = format!("http://{}", socket.local_addr().unwrap());
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let gateway = Gateway::connect(
        format,
        "same".into(),
        (&root, "fixture"),
        Recorder {
            witness: None,
            clock: Arc::new(Ticks(AtomicU64::new(0))),
            emit: Arc::new(move |m| tx.send(m).unwrap()),
        },
    )
    .unwrap();
    let wire = gateway.wire(&request()).unwrap();
    let cancel = Cancel::default();
    for count in [2048, 257, 256] {
        let body = calls(format, count);
        let server = async {
            let (mut conn, received) = broken::receive(&socket).await;
            assert_eq!(received, wire.bytes);
            let sent = conn.write_all(body.as_bytes()).await;
            if count <= 256 {
                sent.unwrap();
            }
        };
        let client = async {
            let mut stream = gateway.send(&wire, &cancel).await.unwrap();
            let mut released = 0;
            let result = crate::collect(&mut *stream, &cancel, |p| {
                if matches!(p, Piece::Block(Block::Call { .. }) | Piece::End(_)) {
                    released += 1;
                }
                Ok(())
            })
            .await;
            if count > 256 {
                assert_eq!(released, 0);
                assert_eq!(result, Err(later()));
                assert_eq!(stream.next().await, None);
                assert!(rx.try_recv().unwrap().retry_reason.is_some());
            } else {
                assert_eq!(released, 257);
                assert_eq!(result.unwrap().last(), Some(&Piece::End(Stop::Calls)));
            }
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(server, client);
        })
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn messages_call_limit() {
    check_calls(Format::Messages).await;
}
#[tokio::test]
async fn responses_call_limit() {
    check_calls(Format::Responses).await;
}

#[tokio::test]
async fn steady_progress_survives_long_thinking_but_has_a_deadline() {
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let root = format!("http://{}", socket.local_addr().unwrap());
    let gateway = Gateway::connect(
        Format::Responses,
        "same".into(),
        (&root, "fixture"),
        Recorder {
            witness: None,
            clock: Arc::new(Ticks(AtomicU64::new(0))),
            emit: Arc::new(|_| {}),
        },
    )
    .unwrap();
    let cancel = Cancel::default();
    let wire = gateway.wire(&request()).unwrap();
    let server = async {
        let (mut conn, _) = broken::receive(&socket).await;
        conn.write_all(b"HTTP/1.0 200 OK\r\n\r\n").await.unwrap();
        conn
    };
    let (mut conn, result) = tokio::join!(server, gateway.send(&wire, &cancel));
    let mut stream = result.unwrap();
    for minute in (0..=120).step_by(4) {
        conn.write_all(b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"more\"}\n\n")
            .await
            .unwrap();
        let piece = stream.next().await;
        if minute == 120 {
            assert_eq!(piece, Some(Err(later())));
            assert_eq!(stream.next().await, None);
            break;
        }
        assert_eq!(piece, Some(Ok(Piece::Text("more".into()))));
        // Real socket reads must not auto-advance to the silence deadline.
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(240)).await;
        tokio::time::resume();
    }
}
