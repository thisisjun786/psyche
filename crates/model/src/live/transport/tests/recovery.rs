// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use super::*;
use psyche_types::{Block, Stop};
use tokio::net::TcpSocket;

const START: &str = concat!(
    "HTTP/1.0 200 OK\r\nContent-Type: text/event-stream\r\n\r\n",
    "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":7}}}\n\n"
);
const END: &str = concat!(
    "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"ok\"}}\n\n",
    "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
    "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"}}\n\n",
    "data: {\"type\":\"message_stop\"}\n\n"
);

enum Loss {
    Refused,
    BeforeHeaders,
    AfterUsage,
}

async fn recover(loss: Loss) {
    let socket = TcpSocket::new_v4().unwrap();
    socket
        .bind((std::net::Ipv4Addr::LOCALHOST, 0).into())
        .unwrap();
    let root = format!("http://{}", socket.local_addr().unwrap());
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let clock = Arc::new(Ticks(AtomicU64::new(10)));
    let gateway = Gateway::connect(
        Format::Messages,
        "same".into(),
        (&root, "fixture"),
        Recorder {
            clock: clock.clone(),
            emit: Arc::new(move |m| tx.send(m).unwrap()),
        },
    )
    .unwrap();
    let cancel = Cancel::default();
    let wire = gateway.wire(&request()).unwrap();
    let listener = if matches!(loss, Loss::Refused) {
        // Reserve the port without listening so another process cannot take it.
        assert!(matches!(
            gateway.send(&wire, &cancel).await,
            Err(ModelError::Later { .. })
        ));
        socket.listen(2).unwrap()
    } else {
        let listener = socket.listen(2).unwrap();
        let (seen, acknowledged) = tokio::sync::oneshot::channel();
        let server = async {
            let (mut conn, body) = broken::receive(&listener).await;
            assert_eq!(body, wire.bytes);
            if matches!(loss, Loss::AfterUsage) {
                conn.write_all(START.as_bytes()).await.unwrap();
                acknowledged.await.unwrap();
            }
            conn.set_zero_linger().unwrap();
        };
        let client = async {
            let result = gateway.send(&wire, &cancel).await;
            if matches!(loss, Loss::BeforeHeaders) {
                assert!(matches!(result, Err(ModelError::Later { .. })));
            } else {
                let mut stream = result.unwrap();
                assert!(matches!(stream.next().await, Some(Ok(Piece::Usage(_)))));
                seen.send(()).unwrap();
                assert_eq!(stream.next().await, Some(Err(later())));
            }
        };
        tokio::join!(server, client);
        listener
    };
    let failed = rx.try_recv().unwrap();
    assert_eq!(failed.first_piece, None);
    if matches!(loss, Loss::AfterUsage) {
        assert_eq!(failed.usage.input, Some(7));
    }
    let retry = gateway.wire(&request()).unwrap();
    assert_eq!(wire.bytes, retry.bytes);
    let server = async {
        let (mut conn, body) = broken::receive(&listener).await;
        assert_eq!(body, wire.bytes);
        conn.write_all(format!("{START}{END}").as_bytes())
            .await
            .unwrap();
    };
    let client = async {
        let mut stream = gateway.send(&retry, &cancel).await.unwrap();
        assert!(matches!(stream.next().await, Some(Ok(Piece::Usage(_)))));
        clock.0.store(100, Ordering::SeqCst);
        let pieces = crate::collect(&mut *stream, &cancel, |_| Ok(()))
            .await
            .unwrap();
        assert!(pieces.contains(&Piece::Block(Block::Text("ok".into()))));
        assert_eq!(pieces.last(), Some(&Piece::End(Stop::Done)));
    };
    tokio::join!(server, client);
    assert_eq!(rx.try_recv().unwrap().first_piece, Some(At(100)));
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn closed_port_then_open() {
    tokio::time::timeout(Duration::from_secs(5), recover(Loss::Refused))
        .await
        .unwrap();
}

#[tokio::test]
async fn reset_before_first_response_byte() {
    tokio::time::timeout(Duration::from_secs(5), recover(Loss::BeforeHeaders))
        .await
        .unwrap();
}

#[tokio::test]
async fn reset_mid_stream_after_usage() {
    tokio::time::timeout(Duration::from_secs(5), recover(Loss::AfterUsage))
        .await
        .unwrap();
}
