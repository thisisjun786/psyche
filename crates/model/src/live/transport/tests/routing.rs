// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use std::process::Command;
use tokio::net::TcpListener;

#[test]
fn loopback_covers_the_whole_ipv4_range_only() {
    for (host, local) in [
        ("127.25.10.9", true),
        ("128.0.0.1", false),
        ("127.0.0.1.invalid", false),
    ] {
        let url = reqwest::Url::parse(&format!("http://{host}")).unwrap();
        assert_eq!(loopback(&url), local);
    }
}

// Run the actual client in a fresh process so no test ever changes the
// process-wide proxy environment of another test.
#[tokio::test]
async fn proxy_routing() {
    if env::var_os("PSYCHE_MODEL_ROUTING_CHILD").is_some() {
        let mut gateway = Gateway::from_env(
            Format::Messages,
            "test".into(),
            Arc::new(Ticks(AtomicU64::new(0))),
            |_| {},
        )
        .unwrap();
        // Resolve the excluded remote name locally, without external DNS.
        let url = reqwest::Url::parse(&gateway.http().url).unwrap();
        if url.host_str() == Some("excluded.invalid") {
            gateway.http().client = gateway_client(&url)
                .resolve(
                    "excluded.invalid",
                    (std::net::Ipv4Addr::LOCALHOST, url.port().unwrap()).into(),
                )
                .build()
                .unwrap();
        }
        let wire = gateway.wire(&request()).unwrap();
        let cancel = Cancel::default();
        let error = refusal(&gateway, &wire, &cancel).await;
        assert!(matches!(error, ModelError::Refused(_)));
        return;
    }
    for (host, direct) in [
        ("gateway.invalid", false),
        ("excluded.invalid", true),
        ("127.0.0.1", true),
        ("LOCALHOST", true),
        ("[::1]", true),
    ] {
        let address = if host == "[::1]" {
            "[::1]:0"
        } else {
            "127.0.0.1:0"
        };
        let gateway = TcpListener::bind(address).await.unwrap();
        let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let root = format!("http://{host}:{}", gateway.local_addr().unwrap().port());
        let proxy_url = format!("http://{}", proxy.local_addr().unwrap());
        let child = tokio::task::spawn_blocking(move || {
            let mut cmd = Command::new(env::current_exe().unwrap());
            for name in ["ALL_PROXY", "HTTPS_PROXY", "NO_PROXY", "REQUEST_METHOD"] {
                cmd.env_remove(name).env_remove(name.to_ascii_lowercase());
            }
            cmd.env("HTTP_PROXY", &proxy_url)
                .env("NO_PROXY", "excluded.invalid")
                .env("http_proxy", &proxy_url)
                .env("ICARUS_BASE_URL", root)
                .env("ICARUS_API_KEY", "routing-fixture")
                .env("PSYCHE_MODEL_ROUTING_CHILD", "1")
                .args(["--exact", "live::transport::tests::routing::proxy_routing"])
                .output()
                .unwrap()
        });
        let (mut conn, received_direct) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::select! {
                c = gateway.accept() => (c.unwrap().0,true),
                c = proxy.accept() => (c.unwrap().0,false),
            }
        })
        .await
        .unwrap();
        let mut bytes = Vec::new();
        let expected = wire::wire_after(&request(), Format::Messages, "test", None).unwrap();
        while !bytes.ends_with(&expected.bytes) {
            assert_ne!(conn.read_buf(&mut bytes).await.unwrap(), 0);
        }
        let sent = std::str::from_utf8(&bytes).unwrap();
        assert!(sent.contains("routing-fixture") && sent.contains("\"start\""));
        conn.write_all(
            b"HTTP/1.0 400 Bad Request\r\n\r\n{\"error\":{\"type\":\"invalid_request_error\"}}",
        )
        .await
        .unwrap();
        drop(conn);
        assert!(child.await.unwrap().status.success());
        assert_eq!(received_direct, direct, "wrong route for {host}");
    }
}

#[tokio::test]
async fn never_follows_a_redirect_with_the_request() {
    for format in [Format::Messages, Format::Responses] {
        let source = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let root = format!("http://{}", source.local_addr().unwrap());
        let gateway = Gateway::connect(
            format,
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
            let (mut conn, body) = broken::receive(&source).await;
            assert_eq!(body, wire.bytes);
            conn.write_all(format!("HTTP/1.0 307 Temporary Redirect\r\nLocation: http://localhost:{}/other\r\nContent-Length: 0\r\n\r\n",target.local_addr().unwrap().port()).as_bytes()).await.unwrap();
        };
        let client = async {
            tokio::select! {
                biased;
                _ = target.accept() => panic!("followed a cross-host redirect"),
                result = refusal(&gateway, &wire, &cancel) => assert!(matches!(result, ModelError::Fatal(_))),
            }
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(server, client);
        })
        .await
        .unwrap();
    }
}
