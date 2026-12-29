// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psyche_types::{Block, Stop};
use tokio::net::TcpListener;

pub(super) const START: &str = concat!(
    "HTTP/1.0 200 OK\r\nContent-Type: text/event-stream\r\n\r\n",
    "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":7}}}\n\n"
);
pub(super) const END: &str = concat!(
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

async fn recover(loss: Loss) -> std::io::Result<()> {
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let address = listener.local_addr().unwrap();
    let root = format!("http://{address}");
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let clock = Arc::new(Ticks(AtomicU64::new(10)));
    let gateway = Gateway::connect(
        Format::Messages,
        "same".into(),
        (&root, "fixture"),
        Recorder {
            witness: None,
            clock: clock.clone(),
            emit: Arc::new(move |m| tx.send(m).unwrap()),
        },
    )
    .unwrap();
    let cancel = Cancel::default();
    let wire = gateway.wire(&request()).unwrap();
    let listener = if matches!(loss, Loss::Refused) {
        // macOS can silently drop connects to a bound, non-listening socket.
        drop(listener);
        let refused = gateway.send(&wire, &cancel).await;
        // Only this bind can return an address collision to the caller.
        let reopened = TcpListener::bind(address).await?;
        assert!(matches!(refused, Err(ModelError::Later { .. })));
        reopened
    } else {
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
    assert_eq!(
        failed.retry_reason,
        Some("The connection to the model failed.")
    );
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
    Ok(())
}

#[tokio::test]
async fn closed_port_then_open() {
    tokio::time::timeout(Duration::from_secs(5), async {
        for _ in 0..5 {
            match recover(Loss::Refused).await {
                Ok(()) => return,
                Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => continue,
                Err(e) => panic!("could not reopen listener: {e}"),
            }
        }
        panic!("another listener claimed the port on all five attempts");
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn reset_before_first_response_byte() {
    tokio::time::timeout(Duration::from_secs(5), recover(Loss::BeforeHeaders))
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn reset_mid_stream_after_usage() {
    tokio::time::timeout(Duration::from_secs(5), recover(Loss::AfterUsage))
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn silent_tls_handshake_is_retryable_after_thirty_seconds() {
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let root = format!("https://{}", listener.local_addr().unwrap());
    let gateway = Gateway::connect(
        Format::Messages,
        "same".into(),
        (&root, "fixture"),
        Recorder {
            witness: None,
            clock: Arc::new(Ticks(AtomicU64::new(10))),
            emit: Arc::new(|_| {}),
        },
    )
    .unwrap();
    let wire = gateway.wire(&request()).unwrap();
    let cancel = Cancel::default();
    // Hold the TLS connection open without answering the ClientHello. This
    // exercises the real connect deadline before any HTTP read can begin.
    let started = tokio::time::Instant::now();
    let send = gateway.send(&wire, &cancel);
    tokio::pin!(send);
    let mut peer = tokio::select! {
        accepted = listener.accept() => accepted.unwrap().0,
        _ = &mut send => panic!("request finished before TCP accept"),
    };
    let mut record_type = [0];
    tokio::select! {
        read = peer.read_exact(&mut record_type) => { read.unwrap(); }
        _ = &mut send => panic!("request finished before TLS handshake"),
    }
    assert_eq!(record_type, [22]);
    // Auto-advance only after real socket readiness has proved TLS started.
    tokio::time::pause();
    assert!(matches!(
        send.await,
        Err(ModelError::Later { after_ms: None })
    ));
    assert!((Duration::from_secs(30)..Duration::from_secs(31)).contains(&started.elapsed()));
}
