// SPDX-License-Identifier: AGPL-3.0-only
//! The connection between two machines. The worker makes every request. The
//! hub answers a poll late, when it has something to say.
//!
//! The hub speaks plain HTTP and belongs on a private network such as a LAN or
//! Tailscale. To cross any other network, put it behind a proxy with TLS.
use crate::{
    hub::Hub,
    key::Digest,
    ledger::{BoxFuture, Error, Refusal},
    records::{Ack, Enroll, Orders, Poll, Report},
    worker::{Auth, Link, LinkError},
};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode, header::AUTHORIZATION},
    response::{IntoResponse, Response},
    routing::post,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{net::IpAddr, sync::Arc, time::Duration};

/// Both sides must speak exactly this while it is unstable.
const BASE: &str = "/fleet/unstable-1";
/// Room for a full batch of reports.
const LIMIT: usize = 8 << 20;

#[derive(Serialize, Deserialize)]
struct Joined {
    node: String,
}
#[derive(Serialize, Deserialize)]
struct NewKey {
    key: Digest,
}
#[derive(Serialize, Deserialize)]
struct Begin {
    job: String,
    epoch: u64,
    act: String,
}
#[derive(Serialize, Deserialize)]
struct Refused {
    refused: Refusal,
}

/// The hub's side. A host can add these routes to a server of its own.
pub fn router(hub: Arc<Hub>) -> Router {
    Router::new()
        .route(&format!("{BASE}/enroll"), post(enroll))
        .route(&format!("{BASE}/rotate"), post(rotate))
        .route(&format!("{BASE}/poll"), post(poll))
        .route(&format!("{BASE}/begin"), post(begin))
        .route(&format!("{BASE}/report"), post(report))
        .layer(DefaultBodyLimit::max(LIMIT))
        .with_state(hub)
}

/// Serve workers until `quit` completes.
///
/// # Errors
/// Fails if the listener does.
pub async fn serve(
    listener: tokio::net::TcpListener,
    hub: Arc<Hub>,
    quit: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    let (stopping, stopped) = tokio::sync::oneshot::channel();
    let server = axum::serve(listener, router(hub)).with_graceful_shutdown(async move {
        quit.await;
        let _ = stopping.send(());
    });
    tokio::select! {
        result = async { server.await } => result,
        // A poll can stay open for a while. Workers ask again on their own.
        () = async {
            let _ = stopped.await;
            tokio::time::sleep(Duration::from_secs(1)).await;
        } => Ok(()),
    }
}

struct Failure(StatusCode, Option<Refusal>);

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        match self.1 {
            Some(refused) => (self.0, Json(Refused { refused })).into_response(),
            None => self.0.into_response(),
        }
    }
}

impl From<LinkError> for Failure {
    fn from(error: LinkError) -> Self {
        match error {
            LinkError::Refused(refusal) => {
                let status = match refusal {
                    Refusal::Key | Refusal::Revoked | Refusal::Invite => StatusCode::UNAUTHORIZED,
                    Refusal::NoSuchJob | Refusal::NoSuchNode => StatusCode::NOT_FOUND,
                    Refusal::Invalid => StatusCode::BAD_REQUEST,
                    _ => StatusCode::CONFLICT,
                };
                Self(status, Some(refusal))
            }
            // The cause stays on the hub.
            LinkError::Away(_) => Self(StatusCode::SERVICE_UNAVAILABLE, None),
        }
    }
}

type Answer<T> = Result<Json<T>, Failure>;
type Body<T> = Result<Json<T>, JsonRejection>;

fn body<T>(body: Body<T>) -> Result<T, Failure> {
    let refused = |_| Failure(StatusCode::BAD_REQUEST, Some(Refusal::Invalid));
    body.map(|Json(body)| body).map_err(refused)
}

fn auth(headers: &HeaderMap) -> Result<Auth, Failure> {
    let sent = headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok());
    let token = sent.and_then(|v| v.strip_prefix("Bearer "));
    let auth = token.and_then(|token| token.split_once('.'));
    auth.map(|(node, key)| Auth::new(node, key))
        .ok_or(Failure(StatusCode::UNAUTHORIZED, Some(Refusal::Key)))
}

async fn enroll(State(hub): State<Arc<Hub>>, sent: Body<Enroll>) -> Answer<Joined> {
    let node = Link::enroll(&*hub, body(sent)?).await?;
    Ok(Json(Joined { node }))
}

async fn rotate(State(hub): State<Arc<Hub>>, head: HeaderMap, sent: Body<NewKey>) -> Answer<()> {
    Link::rotate(&*hub, auth(&head)?, body(sent)?.key).await?;
    Ok(Json(()))
}

async fn poll(State(hub): State<Arc<Hub>>, head: HeaderMap, sent: Body<Poll>) -> Answer<Orders> {
    Ok(Json(Link::poll(&*hub, auth(&head)?, body(sent)?).await?))
}

async fn begin(State(hub): State<Arc<Hub>>, head: HeaderMap, sent: Body<Begin>) -> Answer<()> {
    let Begin { job, epoch, act } = body(sent)?;
    Link::begin(&*hub, auth(&head)?, job, epoch, act).await?;
    Ok(Json(()))
}

async fn report(
    State(hub): State<Arc<Hub>>,
    head: HeaderMap,
    sent: Body<Vec<Report>>,
) -> Answer<Vec<Ack>> {
    Ok(Json(Link::report(&*hub, auth(&head)?, body(sent)?).await?))
}

/// The worker's side.
pub struct HttpLink {
    base: String,
    http: reqwest::Client,
}

impl HttpLink {
    /// `hub` is the address of the hub, such as `http://100.64.0.1:7433`.
    ///
    /// # Errors
    /// Fails if the address is not one of a web server.
    pub fn new(hub: &str) -> Result<Self, Error> {
        let url = reqwest::Url::parse(hub.trim())
            .ok()
            .filter(|url| matches!(url.scheme(), "http" | "https") && url.has_host())
            .filter(|url| url.username().is_empty() && url.password().is_none())
            .ok_or_else(|| Error::Store("expected an http or https address".into()))?;
        let failed = |_| Error::Store("cannot prepare the connection".into());
        // An own provider, so that this never fights with the host over the
        // one that a process can install.
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let mut roots = rustls::RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let tls = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(failed)?
            .with_root_certificates(roots)
            .with_no_client_auth();
        let mut http = reqwest::ClientBuilder::default()
            .use_preconfigured_tls(tls)
            .connect_timeout(Duration::from_secs(10))
            // The key must not follow a redirect.
            .redirect(reqwest::redirect::Policy::none());
        if url.scheme() == "http" {
            // A proxy for the web does not reach a private network.
            http = http.no_proxy();
        }
        let http = http
            .build()
            .map_err(|_| Error::Store("cannot prepare the connection".into()))?;
        Ok(Self::with_client(hub, http))
    }

    /// For a hub whose certificate only this client trusts.
    #[must_use]
    pub fn with_client(hub: &str, http: reqwest::Client) -> Self {
        let base = format!("{}{BASE}", hub.trim().trim_end_matches('/'));
        Self { base, http }
    }

    async fn ask<T: DeserializeOwned>(
        &self,
        path: &str,
        auth: Option<Auth>,
        body: &impl Serialize,
        wait: Duration,
    ) -> Result<T, LinkError> {
        let away = |error: reqwest::Error| {
            // Its text can hold the address but never a header or a body.
            LinkError::Away(error.without_url().to_string())
        };
        let mut request = self
            .http
            .post(format!("{}/{path}", self.base))
            .timeout(wait + Duration::from_secs(30))
            .json_body(body)?;
        if let Some(auth) = auth {
            request = request.bearer_auth(auth.reveal());
        }
        let response = request.send().await.map_err(away)?;
        let status = response.status();
        let bytes = response.bytes().await.map_err(away)?;
        if status.is_success() {
            return serde_json::from_slice(&bytes)
                .map_err(|_| LinkError::Away("the hub's answer cannot be read".into()));
        }
        // Only the hub itself can refuse. A proxy in between is an outage.
        match serde_json::from_slice::<Refused>(&bytes) {
            Ok(body) => Err(body.refused.into()),
            Err(_) => Err(LinkError::Away(format!("the hub answered {status}"))),
        }
    }
}

trait JsonBody: Sized {
    fn json_body(self, body: &impl Serialize) -> Result<Self, LinkError>;
}

impl JsonBody for reqwest::RequestBuilder {
    fn json_body(self, body: &impl Serialize) -> Result<Self, LinkError> {
        let bytes = serde_json::to_vec(body).map_err(|e| LinkError::Away(e.to_string()))?;
        Ok(self.header("content-type", "application/json").body(bytes))
    }
}

impl Link for HttpLink {
    fn enroll(&self, enroll: Enroll) -> BoxFuture<'_, Result<String, LinkError>> {
        Box::pin(async move {
            let joined: Joined = self.ask("enroll", None, &enroll, Duration::ZERO).await?;
            Ok(joined.node)
        })
    }

    fn rotate(&self, auth: Auth, key: Digest) -> BoxFuture<'_, Result<(), LinkError>> {
        Box::pin(async move {
            self.ask("rotate", Some(auth), &NewKey { key }, Duration::ZERO)
                .await
        })
    }

    fn poll(&self, auth: Auth, poll: Poll) -> BoxFuture<'_, Result<Orders, LinkError>> {
        Box::pin(async move {
            let wait = Duration::from_millis(poll.wait);
            self.ask("poll", Some(auth), &poll, wait).await
        })
    }

    fn begin(
        &self,
        auth: Auth,
        job: String,
        epoch: u64,
        act: String,
    ) -> BoxFuture<'_, Result<(), LinkError>> {
        Box::pin(async move {
            let body = Begin { job, epoch, act };
            self.ask("begin", Some(auth), &body, Duration::ZERO).await
        })
    }

    fn report(
        &self,
        auth: Auth,
        reports: Vec<Report>,
    ) -> BoxFuture<'_, Result<Vec<Ack>, LinkError>> {
        Box::pin(async move {
            self.ask("report", Some(auth), &reports, Duration::ZERO)
                .await
        })
    }
}

/// Whether the key would cross an open network in clear text. Names are not
/// resolved, so only an address or a dotted public name counts.
#[must_use]
pub fn exposed(hub: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(hub.trim()) else {
        return false;
    };
    let host = url.host_str().unwrap_or_default();
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if url.scheme() != "http" {
        return false;
    }
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => {
            // Tailscale and other carrier networks use 100.64.0.0/10.
            let [a, b, ..] = ip.octets();
            !(ip.is_loopback()
                || ip.is_private()
                || ip.is_link_local()
                || (a == 100 && b & 0xc0 == 64))
        }
        Ok(IpAddr::V6(ip)) => {
            !(ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local())
        }
        Err(_) => {
            let private = [".local", ".lan", ".internal", ".home.arpa", ".ts.net"];
            host.contains('.') && !private.iter().any(|end| host.ends_with(end))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_clear_text_over_an_open_network_is_worth_a_warning() {
        for quiet in [
            "http://127.0.0.1:7433",
            "http://192.168.0.4:7433",
            "http://100.101.102.103:7433",
            "http://[::1]:7433",
            "http://[fd7a::1]:7433",
            "http://build-box:7433",
            "http://hub.internal:7433",
            "https://hub.example.com",
        ] {
            assert!(!exposed(quiet), "{quiet}");
        }
        for open in ["http://203.0.113.9:7433", "http://hub.example.com"] {
            assert!(exposed(open), "{open}");
        }
    }

    #[test]
    fn an_address_must_be_one_of_a_web_server() {
        for wrong in ["", "hub", "ftp://hub", "http://me:secret@hub"] {
            assert!(HttpLink::new(wrong).is_err(), "{wrong}");
        }
        HttpLink::new("http://hub:7433/").unwrap();
    }
}
