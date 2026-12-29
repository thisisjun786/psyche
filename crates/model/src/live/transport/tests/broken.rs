// SPDX-License-Identifier: AGPL-3.0-only
use super::*;

use psyche_types::{Block, Stop, Usage};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

const PARTIAL_MESSAGES: &str = concat!(
    "data: {\"type\":\"message_start\",\"message\":{}}\n\n",
    "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"broken\",\"name\":\"read\",\"input\":{}}}\n\n",
    "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"path\\\":\\\"aaaaaaaa\"}}\n\n"
);
const PARTIAL_RESPONSES: &str = concat!(
    "data: {\"type\":\"response.created\"}\n\n",
    "data: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"type\":\"function_call\",\"id\":\"unfinished\",\"call_id\":\"broken\",\"name\":\"read\",\"arguments\":\"\"}}\n\n",
    "data: {\"type\":\"response.function_call_arguments.delta\",\"item_id\":\"unfinished\",\"output_index\":0,\"delta\":\"{\\\"path\\\":\\\"aaaaaaaa\"}\n\n"
);
const COMPLETE_MESSAGES: &str = concat!(
    "data: {\"type\":\"message_start\",\"message\":{}}\n\n",
    "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"fresh\",\"name\":\"read\",\"input\":{}}}\n\n",
    "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
    "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":8}}\n\n",
    "data: {\"type\":\"message_stop\"}\n\n"
);
const COMPLETE_RESPONSES: &str = "data: {\"type\":\"response.completed\",\"response\":{\"output\":[{\"type\":\"function_call\",\"id\":\"item\",\"call_id\":\"fresh\",\"name\":\"read\",\"arguments\":\"{}\"}],\"usage\":{\"output_tokens\":8}}}\n\n";

struct Manual(AtomicU64);
impl Clock for Manual {
    fn now(&self) -> At {
        At(self.0.load(Ordering::SeqCst))
    }
}

pub(super) async fn receive(socket: &TcpListener) -> (TcpStream, Vec<u8>) {
    let (stream, _, body) = receive_request(socket).await;
    (stream, body)
}

pub(super) async fn receive_request(socket: &TcpListener) -> (TcpStream, String, Vec<u8>) {
    let mut stream = BufReader::new(socket.accept().await.unwrap().0);
    let mut headers = String::new();
    let mut len = None;
    loop {
        let mut line = String::new();
        assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
        if line == "\r\n" {
            break;
        }
        headers.push_str(&line);
        if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            len = Some(value.trim().parse::<usize>().unwrap());
        }
    }
    let mut body = vec![0; len.unwrap()];
    stream.read_exact(&mut body).await.unwrap();
    (stream.into_inner(), headers, body)
}

#[derive(Clone, Copy)]
enum Failure {
    Server,
    Eof,
    Arguments,
}

async fn scripted(format: Format, failure: Failure) {
    let socket = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let root = format!("http://{}", socket.local_addr().unwrap());
    let clock = Arc::new(Manual(AtomicU64::new(100)));
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let gateway = Gateway::connect(
        format,
        "same".into(),
        (&root, "fixture"),
        Recorder {
            witness: None,
            clock: clock.clone(),
            emit: Arc::new(move |o| tx.send(o).unwrap()),
        },
    )
    .unwrap();
    let request = request();
    let wire = gateway.wire(&request).unwrap();
    let peer = tokio::spawn(async move {
        let (start, fail, success) = match format {
            Format::Messages => (
                PARTIAL_MESSAGES,
                "data: {\"type\":\"error\",\"error\":{\"type\":\"server_error\"}}\n\n",
                COMPLETE_MESSAGES,
            ),
            Format::Responses => (
                PARTIAL_RESPONSES,
                "data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"code\":\"server_error\"}}}\n\n",
                COMPLETE_RESPONSES,
            ),
        };
        let head = "HTTP/1.0 200 OK\r\nContent-Type: text/event-stream\r\n\r\n";
        let (mut first, a) = receive(&socket).await;
        first.write_all(head.as_bytes()).await.unwrap();
        first.write_all(start.as_bytes()).await.unwrap();
        clock.0.store(216_100, Ordering::SeqCst);
        match failure {
            Failure::Server => first.write_all(fail.as_bytes()).await.unwrap(),
            Failure::Eof => first.shutdown().await.unwrap(),
            Failure::Arguments => {
                let end = match format {
                    Format::Messages => concat!(
                        "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
                        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":4}}\n\n",
                        "data: {\"type\":\"message_stop\"}\n\n"
                    ),
                    Format::Responses => concat!(
                        r#"data: {"type":"response.completed","response":{"usage":{"output_tokens":4},"output":[{"type":"function_call","id":"unfinished","call_id":"broken","name":"read","arguments":"{\"path\":\"aaaaaaaa"}]}}"#,
                        "\n\n"
                    ),
                };
                first.write_all(end.as_bytes()).await.unwrap();
            }
        }
        let (mut second, b) = receive(&socket).await;
        second.write_all(head.as_bytes()).await.unwrap();
        second.write_all(success.as_bytes()).await.unwrap();
        (a, b)
    });
    let cancel = Cancel::default();
    let mut broken = gateway.send(&wire, &cancel).await.unwrap();
    loop {
        match broken.next().await {
            Some(Ok(Piece::Usage(_) | Piece::Text(_))) => continue,
            Some(Err(error)) => {
                match failure {
                    Failure::Arguments => {
                        assert!(matches!(error, ModelError::MalformedStream(_)));
                        assert!(!format!("{error:?}").contains("aaaaaaaa"));
                    }
                    Failure::Server | Failure::Eof => assert_eq!(error, later()),
                }
                break;
            }
            other => panic!("incomplete call escaped or retry lost: {other:?}"),
        }
    }
    assert_eq!(broken.next().await, None);
    let measurement = rx.try_recv().unwrap();
    let output = matches!(failure, Failure::Arguments).then_some(4);
    assert_eq!(
        measurement.usage,
        Usage {
            output,
            ..Usage::default()
        }
    );
    assert_eq!(
        measurement.retry_reason,
        Some(match failure {
            Failure::Server => "The model gateway reported a temporary failure.",
            Failure::Arguments if format == Format::Responses =>
                "Responses function arguments must be a complete JSON object.",
            Failure::Arguments | Failure::Eof =>
                "The model returned an invalid or incomplete answer.",
        })
    );
    assert!(!measurement.rejected);
    let first = measurement.receipt((1, 1), &wire, None, None);
    assert_eq!(first.miss_reason.as_deref(), Some("first"));
    assert_eq!(first.first_piece_ms, None);
    assert_eq!(first.sent_ms, 100);
    assert_eq!(first.ended_ms, 216_100);
    assert_eq!(
        (first.plain, first.read, first.written, first.output),
        (None, None, None, output)
    );
    let next = gateway.wire(&request).unwrap();
    let mut second = gateway.send(&next, &cancel).await.unwrap();
    let mut calls = Vec::new();
    loop {
        match second.next().await.unwrap().unwrap() {
            Piece::End(reason) => {
                assert_eq!(reason, Stop::Calls);
                break;
            }
            Piece::Block(Block::Call { id, args, .. }) => calls.push((id, args.0)),
            Piece::Block(_) | Piece::Usage(_) | Piece::Text(_) => {}
        }
    }
    assert_eq!(calls, [("fresh".to_owned(), "{}".to_owned())]);
    let retry = rx
        .try_recv()
        .unwrap()
        .receipt((1, 2), &next, None, Some((&wire, &first)));
    assert_eq!(first.front, retry.front);
    assert_eq!(retry.first_piece_ms, Some(216_100));
    assert_eq!(retry.output, Some(8));
    assert_eq!(retry.attempt, 2);
    assert!(rx.try_recv().is_err());
    let (a, b) = peer.await.unwrap();
    assert_eq!(a, wire.bytes);
    assert_eq!(b, a);
}

async fn bounded(format: Format, failure: Failure) {
    tokio::time::timeout(Duration::from_secs(10), scripted(format, failure))
        .await
        .unwrap()
}

#[tokio::test]
async fn failed_response_preserves_reported_usage_without_releasing_a_call() {
    let socket = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let root = format!("http://{}", socket.local_addr().unwrap());
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let gateway = Gateway::connect(
        Format::Responses,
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
    let server = tokio::spawn(async move {
        let (mut stream, _) = receive(&socket).await;
        let failed = r#"{"type":"response.failed","response":{"error":{"code":"server_error"},"usage":{"input_tokens":12,"input_tokens_details":{"cached_tokens":7},"output_tokens":2}}}"#;
        stream
            .write_all(
                format!("HTTP/1.0 200 OK\r\n\r\n{PARTIAL_RESPONSES}data: {failed}\n\n").as_bytes(),
            )
            .await
            .unwrap();
    });
    let cancel = Cancel::default();
    let mut stream = gateway.send(&wire, &cancel).await.unwrap();
    let Some(Ok(Piece::Usage(journal))) = stream.next().await else {
        panic!("lost error usage from the journal stream");
    };
    assert_eq!(stream.next().await, Some(Err(later())));
    let usage = rx.try_recv().unwrap().usage;
    assert_eq!(journal, usage);
    assert_eq!(
        (
            usage.input,
            usage.cache_read,
            usage.cache_write,
            usage.output
        ),
        (Some(5), Some(7), None, Some(2))
    );
    server.await.unwrap();
}

#[tokio::test]
async fn messages_half_call_then_server_error() {
    bounded(Format::Messages, Failure::Server).await
}
#[tokio::test]
async fn responses_half_call_then_server_error() {
    bounded(Format::Responses, Failure::Server).await
}
#[tokio::test]
async fn messages_half_call_then_eof() {
    bounded(Format::Messages, Failure::Eof).await
}
#[tokio::test]
async fn responses_half_call_then_eof() {
    bounded(Format::Responses, Failure::Eof).await
}

#[tokio::test]
async fn messages_retries_broken_arguments() {
    bounded(Format::Messages, Failure::Arguments).await
}
#[tokio::test]
async fn responses_retries_broken_arguments() {
    bounded(Format::Responses, Failure::Arguments).await
}
