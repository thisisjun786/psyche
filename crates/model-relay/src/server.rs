// SPDX-License-Identifier: AGPL-3.0-only
//! The HTTP side of a hub. No request here can make a token.
use crate::{
    bind,
    desk::{Admitted, Relay},
    grant::{Grant, TokenId},
};
use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited, combinators::UnsyncBoxBody};
use hyper::{
    Method, Request, Response, StatusCode,
    body::{Body, Frame, Incoming},
    header::{AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE, HeaderValue, ORIGIN, RETRY_AFTER},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use psys_model::relay::{ATTEMPTS, Attempt, Event, PING_SECONDS, ROUTES, Refusal, Refused, Routes};
use psys_types::Cancel;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use serde::Serialize;
use std::{
    convert::Infallible,
    io,
    net::SocketAddr,
    path::PathBuf,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{Semaphore, mpsc},
    task::JoinSet,
    time::Sleep,
};
use tokio_rustls::TlsAcceptor;

/// A long conversation with pictures fits.
const LARGEST: usize = 64 * 1024 * 1024;
/// How long a connection may take for its handshake, head or body.
const PATIENCE: Duration = Duration::from_secs(60);
const CONNECTIONS: usize = 256;
/// How often the hub looks for tokens that another process revoked.
const SWEEP: Duration = Duration::from_secs(1);
const PING: Duration = Duration::from_secs(PING_SECONDS);

/// PEM files with the hub's certificate chain and its private key.
#[derive(Clone, Debug)]
pub struct Certificate {
    pub chain: PathBuf,
    pub key: PathBuf,
}

/// An open port on an address that a hub may use.
pub struct Door {
    listener: TcpListener,
    tls: Option<TlsAcceptor>,
}

fn acceptor(files: &Certificate) -> io::Result<TlsAcceptor> {
    let unusable = |_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "unusable TLS certificate or key",
        )
    };
    let chain = CertificateDer::pem_file_iter(&files.chain)
        .and_then(Iterator::collect::<Result<Vec<_>, _>>)
        .map_err(|error| unusable(error.to_string()))?;
    let key =
        PrivateKeyDer::from_pem_file(&files.key).map_err(|error| unusable(error.to_string()))?;
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .and_then(|config| config.with_no_client_auth().with_single_cert(chain, key))
        .map_err(|error| unusable(error.to_string()))?;
    Ok(TlsAcceptor::from(Arc::new(config)))
}

impl Door {
    /// Listen on one address. `everywhere` is the owner's explicit choice to
    /// use every interface, which also needs a certificate.
    ///
    /// # Errors
    /// Fails with [`bind::Closed`] inside if a hub may not use the address, or if
    /// the port or certificate cannot be used.
    pub async fn open(
        address: SocketAddr,
        certificate: Option<&Certificate>,
        everywhere: bool,
    ) -> io::Result<Self> {
        bind::allowed(address.ip(), certificate.is_some(), everywhere)?;
        Ok(Self {
            tls: certificate.map(acceptor).transpose()?,
            listener: TcpListener::bind(address).await?,
        })
    }

    /// # Errors
    /// Fails if the port was closed.
    pub fn address(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    /// Serve workers until `stop` is ready. Then stop every attempt and wait
    /// for its receipt.
    pub async fn serve(self, relay: Arc<Relay>, stop: impl Future<Output = ()>) {
        let places = Arc::new(Semaphore::new(CONNECTIONS));
        let mut connections = JoinSet::new();
        let mut sweep = tokio::time::interval(SWEEP);
        tokio::pin!(stop);
        loop {
            let accepted = tokio::select! {
                biased;
                () = &mut stop => break,
                _ = sweep.tick() => {
                    relay.sweep();
                    while connections.try_join_next().is_some() {}
                    continue;
                }
                accepted = self.listener.accept() => accepted,
            };
            let (stream, peer) = match accepted {
                Ok(accepted) => accepted,
                Err(_) => {
                    // Out of file descriptors, for example. It can pass.
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            };
            // Every interface can include one that faces the internet.
            if !bind::private(peer.ip()) {
                continue;
            }
            let Ok(place) = places.clone().try_acquire_owned() else {
                continue;
            };
            let (relay, tls) = (relay.clone(), self.tls.clone());
            connections.spawn(async move {
                connection(stream, tls, relay).await;
                drop(place);
            });
        }
        relay.close().await;
        connections.shutdown().await;
    }
}

/// Notice a worker that vanished without closing its connection.
fn watch(stream: &TcpStream) {
    let socket = socket2::SockRef::from(stream);
    let probe = socket2::TcpKeepalive::new()
        .with_time(Duration::from_secs(30))
        .with_interval(Duration::from_secs(10));
    let _ = socket.set_tcp_keepalive(&probe);
    #[cfg(target_os = "linux")]
    let _ = socket.set_tcp_user_timeout(Some(PATIENCE));
    let _ = stream.set_nodelay(true);
}

async fn connection(stream: TcpStream, tls: Option<TlsAcceptor>, relay: Arc<Relay>) {
    watch(&stream);
    match tls {
        None => speak(stream, relay).await,
        Some(tls) => {
            if let Ok(Ok(stream)) = tokio::time::timeout(PATIENCE, tls.accept(stream)).await {
                speak(stream, relay).await;
            }
        }
    }
}

async fn speak(
    stream: impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    relay: Arc<Relay>,
) {
    let service = service_fn(move |request| {
        let relay = relay.clone();
        async move {
            let known = bearer(&relay, &request);
            Ok::<_, Infallible>(answer(&relay, known, request).await)
        }
    });
    let _ = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(PATIENCE)
        .serve_connection(TokioIo::new(stream), service)
        .await;
}

/// An answer of the hub. Dropping it stops the attempt it carries.
pub type Reply = Response<UnsyncBoxBody<Bytes, Infallible>>;

fn json(status: StatusCode, value: &impl Serialize) -> Reply {
    let body = serde_json::to_vec(value).unwrap_or_default();
    let mut reply = Response::new(Full::new(Bytes::from(body)).boxed_unsync());
    *reply.status_mut() = status;
    let headers = reply.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    reply
}

fn refused(why: &Refused) -> Reply {
    let status = StatusCode::from_u16(why.error.status());
    let mut reply = json(status.unwrap_or(StatusCode::BAD_REQUEST), why);
    if matches!(why.error, Refusal::Busy | Refusal::Unavailable) {
        let headers = reply.headers_mut();
        headers.insert(RETRY_AFTER, HeaderValue::from_static("1"));
    }
    reply
}

fn bearer(relay: &Relay, request: &Request<Incoming>) -> Option<(TokenId, Grant)> {
    let header = request.headers().get(AUTHORIZATION)?.to_str().ok()?;
    relay.grants().find(header.strip_prefix("Bearer ")?)
}

/// Answer one request of the [protocol](psys_model::relay) for a host that runs
/// its own server and checks tokens itself. `known` is the token with what it
/// allows, or `None` for one that is wrong or has ended.
///
/// The host checks that the peer is [`bind::private`], calls
/// [`Relay::stop_token`] when a token ends and [`Relay::close`] before it stops.
pub async fn answer<B>(
    relay: &Arc<Relay>,
    known: Option<(TokenId, Grant)>,
    request: Request<B>,
) -> Reply
where
    B: Body<Data = Bytes>,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    match route(relay, known, request).await {
        Ok(reply) => reply,
        Err(why) => refused(&why),
    }
}

async fn route<B>(
    relay: &Arc<Relay>,
    known: Option<(TokenId, Grant)>,
    request: Request<B>,
) -> Result<Reply, Refused>
where
    B: Body<Data = Bytes>,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    let refuse = |error| Refused {
        error,
        record: None,
    };
    // Workers are programs. Only a web page sends this header.
    if request.headers().contains_key(ORIGIN) {
        return Err(refuse(Refusal::Origin));
    }
    let (token, grant) = known.ok_or_else(|| refuse(Refusal::Unauthorized))?;
    let path = request.uri().path().to_owned();
    let attempt = path
        .strip_prefix(ATTEMPTS)
        .and_then(|rest| rest.strip_prefix('/'));
    match (request.method(), attempt) {
        (&Method::GET, None) if path == ROUTES => {
            let routes = relay.routes(&grant);
            Ok(json(StatusCode::OK, &Routes { routes }))
        }
        (&Method::GET, Some(id)) => Ok(json(StatusCode::OK, &relay.record(&grant, id)?)),
        (&Method::DELETE, Some(id)) => Ok(json(StatusCode::OK, &relay.stop(&grant, id).await?)),
        (&Method::POST, None) if path == ATTEMPTS => {
            let body = Limited::new(request.into_body(), LARGEST).collect();
            let body = tokio::time::timeout(PATIENCE, body)
                .await
                .map_err(|_| refuse(Refusal::Invalid))?
                .map_err(|_| refuse(Refusal::TooLarge))?
                .to_bytes();
            let ask: Attempt =
                serde_json::from_slice(&body).map_err(|_| refuse(Refusal::Invalid))?;
            let Admitted { events, cancel } = relay.admit(token, &grant, ask)?;
            let stream = Stream {
                events,
                cancel,
                ping: Box::pin(tokio::time::sleep(PING)),
            };
            let mut reply = Response::new(stream.boxed_unsync());
            let headers = reply.headers_mut();
            headers.insert(CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
            headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
            Ok(reply)
        }
        _ => Err(refuse(Refusal::NotFound)),
    }
}

/// The events of one attempt. The server drops it when the worker is gone,
/// and that stops the attempt, whatever it is waiting for.
struct Stream {
    events: mpsc::Receiver<Event>,
    cancel: Cancel,
    ping: Pin<Box<Sleep>>,
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl Body for Stream {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        let event = match self.events.poll_recv(context) {
            Poll::Ready(None) => return Poll::Ready(None),
            Poll::Ready(Some(event)) => event,
            Poll::Pending => match self.ping.as_mut().poll(context) {
                Poll::Ready(()) => Event::Ping,
                Poll::Pending => return Poll::Pending,
            },
        };
        let next = tokio::time::Instant::now() + PING;
        self.ping.as_mut().reset(next);
        let mut line = b"data: ".to_vec();
        if serde_json::to_writer(&mut line, &event).is_err() {
            return Poll::Ready(None);
        }
        line.extend_from_slice(b"\n\n");
        Poll::Ready(Some(Ok(Frame::data(line.into()))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_quiet_stream_pings_and_leaving_it_stops_the_attempt() {
        let (_quiet, events) = mpsc::channel(1);
        let cancel = Cancel::default();
        let mut stream = Stream {
            events,
            cancel: cancel.clone(),
            ping: Box::pin(tokio::time::sleep(PING)),
        };
        for _ in 0..2 {
            let before = tokio::time::Instant::now();
            let frame = stream.frame().await.unwrap().unwrap();
            let line = frame.into_data().unwrap();
            let line = line.strip_prefix(b"data: ").unwrap();
            assert_eq!(serde_json::from_slice::<Event>(line).unwrap(), Event::Ping);
            assert_eq!(before.elapsed().as_secs(), 15);
        }
        drop(stream);
        assert!(cancel.is_cancelled());
    }
}
