// SPDX-License-Identifier: AGPL-3.0-only
//! Reaches a DevTools endpoint, on this computer or at a hosted browser.
use psys_surface::Error;
use rustls::{ClientConfig, RootCertStore, pki_types::ServerName};
use serde_json::Value;
use std::{fmt::Display, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpStream,
    time::timeout,
};
use tokio_rustls::TlsConnector;
use tokio_tungstenite::{
    WebSocketStream, client_async_with_config,
    tungstenite::{client::IntoClientRequest, protocol::WebSocketConfig},
};

const PATIENCE: Duration = Duration::from_secs(30);

pub trait Stream: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Stream for T {}
pub type Socket = WebSocketStream<Box<dyn Stream>>;

/// An endpoint often carries a token, so no message repeats it.
fn failed(step: &str, error: impl Display) -> Error {
    Error::Refused(format!("{step}: {error}"))
}

/// Its own provider, so that this never depends on the one a host installed.
fn tls() -> Result<ClientConfig, Error> {
    let roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    Ok(ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|error| failed("TLS", error))?
        .with_root_certificates(roots)
        .with_no_client_auth())
}

/// `endpoint` is the socket itself (`ws`, `wss`) or the address that tells it (`http`, `https`).
pub async fn dial(endpoint: &str) -> Result<Socket, Error> {
    timeout(PATIENCE, async {
        if endpoint.starts_with("http://") || endpoint.starts_with("https://") {
            open(&discover(endpoint).await?).await
        } else {
            open(endpoint).await
        }
    })
    .await
    .map_err(|_| Error::Late)?
}

async fn discover(endpoint: &str) -> Result<String, Error> {
    let unread = |error: reqwest::Error| failed("the browser's endpoint", error.without_url());
    let mut address = reqwest::Url::parse(endpoint).map_err(|e| failed("the endpoint", e))?;
    let path = format!("{}/json/version", address.path().trim_end_matches('/'));
    address.set_path(&path);
    // The socket that follows takes no proxy either.
    let client = reqwest::ClientBuilder::default()
        .use_preconfigured_tls(tls()?)
        .no_proxy()
        .build()
        .map_err(unread)?;
    let reply = client.get(address).send().await.map_err(unread)?;
    let reply = reply.error_for_status().map_err(unread)?;
    let about: Value = serde_json::from_slice(&reply.bytes().await.map_err(unread)?)
        .map_err(|error| failed("the browser's endpoint", error))?;
    about["webSocketDebuggerUrl"]
        .as_str()
        .map(Into::into)
        .ok_or_else(|| Error::Refused("the endpoint names no webSocketDebuggerUrl".into()))
}

async fn open(endpoint: &str) -> Result<Socket, Error> {
    let request = endpoint
        .into_client_request()
        .map_err(|error| failed("the endpoint", error))?;
    let uri = request.uri();
    let secure = match uri.scheme_str() {
        Some("ws") => false,
        Some("wss") => true,
        _ => {
            return Err(Error::Refused(
                "use a ws, wss, http or https endpoint".into(),
            ));
        }
    };
    let host = uri.host().unwrap_or_default();
    let host = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_owned();
    let port = uri.port_u16().unwrap_or(if secure { 443 } else { 80 });
    let plain = TcpStream::connect((host.as_str(), port))
        .await
        .map_err(|error| failed("connect", error))?;
    plain
        .set_nodelay(true)
        .map_err(|error| failed("connect", error))?;
    let stream: Box<dyn Stream> = if secure {
        let name = ServerName::try_from(host).map_err(|error| failed("TLS", error))?;
        let connector = TlsConnector::from(Arc::new(tls()?));
        let stream = connector.connect(name, plain).await;
        Box::new(stream.map_err(|error| failed("TLS", error))?)
    } else {
        Box::new(plain)
    };
    // A picture of a long page is larger than the usual limits.
    let limits = WebSocketConfig::default()
        .max_message_size(None)
        .max_frame_size(None);
    let (socket, _) = client_async_with_config(request, stream, Some(limits))
        .await
        .map_err(|error| failed("the browser's socket", error))?;
    Ok(socket)
}
