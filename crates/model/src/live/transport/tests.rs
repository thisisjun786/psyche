// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psys_types::At;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
mod broken;
mod classification;
mod limits;
mod recovery;
mod retry;
mod riya;
mod routing;

/// The error of a send that no answer followed. Its usage comes first.
async fn refusal(gateway: &Gateway, wire: &Wire, cancel: &Cancel) -> ModelError {
    let mut stream = match gateway.send(wire, cancel).await {
        Ok(stream) => stream,
        Err(error) => return error,
    };
    assert!(matches!(stream.next().await, Some(Ok(Piece::Usage(_)))));
    let error = stream.next().await.unwrap().unwrap_err();
    assert_eq!(stream.next().await, None);
    error
}

struct Ticks(AtomicU64);
impl Clock for Ticks {
    fn now(&self) -> At {
        At(self.0.fetch_add(1, Ordering::Relaxed))
    }
}

#[tokio::test(start_paused = true)]
async fn cancellation_wakes_a_pending_read_without_advancing_time() {
    let cancel = Cancel::default();
    // Cancel after the first poll of the cancellation branch. The read
    // itself never wakes the task, so a lost wake would reach the timeout.
    let read = async {
        cancel.cancel();
        std::future::pending().await
    };
    let start = tokio::time::Instant::now();
    assert_eq!(
        interruptible::<()>(&cancel, read, &mut None).await,
        Err(ModelError::Cancelled)
    );
    assert_eq!(start.elapsed(), Duration::ZERO);
}

#[tokio::test(start_paused = true)]
async fn silent_read_closes_at_five_minutes_and_cancel_wins_over_ready_data() {
    let cancel = Cancel::default();
    let mut reason = None;
    let pending = interruptible::<()>(&cancel, std::future::pending(), &mut reason);
    tokio::pin!(pending);
    assert!(
        tokio::time::timeout(Duration::from_secs(299), &mut pending)
            .await
            .is_err()
    );
    tokio::time::advance(Duration::from_secs(1)).await;
    assert!(matches!(pending.await, Err(ModelError::Later { .. })));
    cancel.cancel();
    assert_eq!(
        interruptible(&cancel, async { Ok(()) }, &mut None).await,
        Err(ModelError::Cancelled)
    );
}

#[tokio::test]
async fn retry_sends_identical_bytes_and_each_attempt_has_its_own_clock_samples() {
    let socket = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let root = format!("http://{}", socket.local_addr().unwrap());
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let recorder = Recorder {
        witness: None,
        clock: Arc::new(Ticks(AtomicU64::new(10))),
        emit: Arc::new(move |obs| tx.send(obs).unwrap()),
    };
    let model = Gateway::connect(
        Format::Responses,
        "same".into(),
        (&root, "fixture"),
        recorder,
    )
    .unwrap();
    let bytes = br#"{"model":"example","metadata":{"user_id":"same"},"input":[]}"#.to_vec();
    let w = Wire {
        plain: bytes.clone(),
        bytes: bytes.clone(),
        ends: vec![],
        marks: vec![],
        once: false,
    };
    let remote = tokio::spawn(async move {
        for answer in [
            "429 Too Many Requests\r\nRetry-After: 2\r\n\r\n{}",
            "200 OK\r\n\r\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"hi\"}\n\ndata: {\"type\":\"response.completed\",\"response\":{\"output\":[],\"usage\":{\"output_tokens\":3}}}\n\n",
            "200 OK\r\n\r\ndata: {\"type\":\"response.completed\",\"response\":{\"output\":[]}}\n\n",
            "200 OK\r\n\r\ndata: {\"type\":\"response.created\"}\n\n",
        ] {
            let (mut conn, _) = socket.accept().await.unwrap();
            let mut received = Vec::new();
            while !received.ends_with(&bytes) {
                assert_ne!(conn.read_buf(&mut received).await.unwrap(), 0);
            }
            let request = std::str::from_utf8(&received).unwrap();
            assert_eq!(request.split_once("\r\n\r\n").unwrap().1.as_bytes(), bytes);
            assert!(request.contains("session_id: same"));
            conn.write_all(format!("HTTP/1.0 {answer}").as_bytes())
                .await
                .unwrap();
        }
    });
    let cancel = Cancel::default();
    assert_eq!(
        refusal(&model, &w, &cancel).await,
        ModelError::Later {
            after_ms: Some(2000)
        }
    );
    let a = rx.recv().await.unwrap();
    assert_eq!(a.first_piece, None);
    assert_eq!(a.ended, At(11));
    let mut stream = model.start(&w, &cancel).await.unwrap();
    assert_eq!(stream.next().await, Some(Ok(Piece::Text("hi".into()))));
    assert!(matches!(stream.next().await, Some(Ok(Piece::Usage(_)))));
    assert!(matches!(stream.next().await, Some(Ok(Piece::End(_)))));
    let b = rx.recv().await.unwrap();
    assert_eq!(
        (b.sent, b.first_piece, b.ended),
        (At(12), Some(At(13)), At(14))
    );
    assert_eq!(b.usage.output, Some(3));
    let mut empty = model.start(&w, &cancel).await.unwrap();
    assert!(matches!(empty.next().await, Some(Ok(Piece::Usage(_)))));
    assert!(matches!(empty.next().await, Some(Ok(Piece::End(_)))));
    assert_eq!(rx.try_recv().unwrap().first_piece, None);
    let mut broken = model.start(&w, &cancel).await.unwrap();
    assert_eq!(broken.next().await, Some(Err(later())));
    assert_eq!(broken.next().await, None);
    assert_eq!(rx.recv().await.unwrap().first_piece, None);
    remote.await.unwrap();
    let (cancel_tx, mut cancel_rx) = tokio::sync::mpsc::unbounded_channel();
    let scoped = model.with_observer(move |obs| cancel_tx.send(obs).unwrap());
    cancel.cancel();
    assert!(matches!(
        scoped.start(&w, &cancel).await,
        Err(ModelError::Cancelled)
    ));
    let cancelled = cancel_rx.try_recv().unwrap();
    assert_eq!(cancelled.first_piece, None);
    assert_eq!(cancelled.usage, psys_types::Usage::default());
    assert!(rx.try_recv().is_err());
}

fn request() -> Request {
    use psys_types::{Affinity, Block, ConversationItem, Lane, Role};
    let lane = Lane("test".into());
    Request {
        model: "fixture".into(),
        thinking: None,
        effort: "low".into(),
        max_output: 256,
        affinity: Affinity::Lane(lane.clone()),
        lane,
        tools: vec![],
        instructions: Default::default(),
        messages: vec![ConversationItem {
            role: Role::User,
            blocks: vec![Block::Text("start".into())],
        }],
        shape: None,
    }
}

impl Gateway {
    fn http(&mut self) -> &mut Http {
        let Carrier::Http(http) = &mut self.carrier else {
            panic!("not an HTTP connection");
        };
        http
    }
    fn connect(
        format: Format,
        affinity: String,
        credentials: (&str, &str),
        recorder: Recorder,
    ) -> Result<Self, ModelError> {
        Self::open(format, affinity, credentials, recorder, None)
    }
}
