// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psyche_types::Stop;
use tokio::net::TcpListener;

fn fixture(root: &str) -> (Gateway, tokio::sync::mpsc::UnboundedReceiver<Measurement>) {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let gateway = Gateway::connect(
        Format::Messages,
        "same".into(),
        (root, "fixture"),
        Recorder {
            witness: None,
            clock: Arc::new(Ticks(AtomicU64::new(10))),
            emit: Arc::new(move |m| tx.send(m).unwrap()),
        },
    )
    .unwrap();
    (gateway, rx)
}

fn recovering_dns(
    addr: std::net::SocketAddr,
) -> (Gateway, tokio::sync::mpsc::UnboundedReceiver<Measurement>) {
    let (mut gateway, rx) = fixture(&format!("http://gateway.invalid:{}", addr.port()));
    let calls = AtomicU64::new(0);
    let resolver = Resolver(move |_: Name| {
        let failed = calls.fetch_add(1, Ordering::SeqCst) == 0;
        async move {
            if failed {
                return Err(std::io::Error::other("gateway.invalid fixture"));
            }
            Ok(Box::new(std::iter::once(addr)) as Addrs)
        }
    });
    gateway.http().client = ClientBuilder::default()
        .no_proxy()
        .dns_resolver(Arc::new(resolver))
        .build()
        .unwrap();
    (gateway, rx)
}

#[tokio::test]
async fn lookup_failure_then_same_request_succeeds() {
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let (gateway, mut rx) = recovering_dns(listener.local_addr().unwrap());
    let cancel = Cancel::default();
    let wire = gateway.wire(&request()).unwrap();
    let failed = gateway.send(&wire, &cancel).await.err();
    assert_eq!(failed, Some(later()));
    let first = rx.try_recv().unwrap();
    assert_eq!(first.first_piece, None);
    assert_eq!(
        first.retry_reason,
        Some("Name lookup for the model gateway failed.")
    );
    let server = async {
        let (mut conn, body) = broken::receive(&listener).await;
        assert_eq!(body, wire.bytes);
        conn.write_all(format!("{}{}", recovery::START, recovery::END).as_bytes())
            .await
            .unwrap();
    };
    let client = async {
        let mut stream = gateway.send(&wire, &cancel).await.unwrap();
        let pieces = crate::collect(&mut *stream, &cancel, |_| Ok(()))
            .await
            .unwrap();
        assert_eq!(pieces.last(), Some(&Piece::End(Stop::Done)));
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(server, client);
    })
    .await
    .unwrap();
    assert_eq!(rx.try_recv().unwrap().retry_reason, None);
}

#[tokio::test]
async fn exhausted_retry_reports_the_last_failure_without_request_data() {
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let (gateway, mut rx) = recovering_dns(listener.local_addr().unwrap());
    let cancel = Cancel::default();
    let wire = gateway.wire(&request()).unwrap();
    let server = async {
        let (mut conn, body) = broken::receive(&listener).await;
        assert_eq!(body, wire.bytes);
        conn.write_all(recovery::START.as_bytes()).await.unwrap();
        conn.shutdown().await.unwrap();
    };
    let client = async {
        // The caller allows one retry. DNS recovers, then the answer ends early.
        for (attempt, expected) in [
            (1, "Name lookup for the model gateway failed."),
            (2, "The model returned an invalid or incomplete answer."),
        ] {
            let result = match gateway.send(&wire, &cancel).await {
                Err(error) => Err(error),
                Ok(mut stream) => crate::collect(&mut *stream, &cancel, |_| Ok(())).await,
            };
            assert_eq!(result, Err(later()));
            let measurement = rx.try_recv().unwrap();
            let reason = measurement.retry_reason;
            let receipt = measurement.receipt((1, attempt), &wire, None, None);
            assert_eq!(receipt.attempt, attempt);
            assert_eq!(reason, Some(expected));
        }
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(server, client);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn untrusted_certificate_is_permanent() {
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let (gateway, _rx) = fixture(&format!("https://{addr}"));
    let signed = rcgen::generate_simple_self_signed([addr.ip().to_string()]).unwrap();
    let key = rustls::pki_types::PrivatePkcs8KeyDer::from(signed.signing_key.serialize_der());
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(vec![signed.cert.der().clone()], key.into())
    .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let server = async {
        let (socket, _) = listener.accept().await.unwrap();
        assert!(acceptor.accept(socket).await.is_err());
    };
    let client = async {
        let cancel = Cancel::default();
        let wire = gateway.wire(&request()).unwrap();
        assert_eq!(
            gateway.send(&wire, &cancel).await.err(),
            Some(ModelError::Fatal(
                "Model certificate was not accepted".into()
            ))
        );
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(server, client);
    })
    .await
    .unwrap();
}

#[test]
fn invalid_address_is_permanent_and_does_not_start_an_attempt() {
    let result = Gateway::connect(
        Format::Messages,
        "same".into(),
        ("not an address", "fixture"),
        Recorder {
            witness: None,
            clock: Arc::new(Ticks(AtomicU64::new(10))),
            emit: Arc::new(|_| panic!("invalid address was sent")),
        },
    );
    assert_eq!(
        result.err(),
        Some(ModelError::Fatal("Invalid model configuration".into()))
    );
}
