// SPDX-License-Identifier: AGPL-3.0-only
//! A worker's connection to its hub. The hub holds every key and sign-in and
//! sends each attempt once. Only the worker's core decides about another one.
//!
//! A stream that breaks off is not a failure yet. The worker first asks the hub
//! what became of the attempt. An answer that had begun, or whose end nobody
//! can confirm, stops the run instead of being asked for again.
use super::{
    Clock, Gateway, Recorder, SendGuard,
    failure::{later, malformed},
    riya,
    sse::Frames,
    transport::{Carrier, MAX_ATTEMPT, hub_client, loopback},
};
use crate::relay::{
    self, ATTEMPTS, Attempt, BUSY_MS, Event, PING_SECONDS, ROUTES, Record, Refusal, Refused, Route,
    Routes, State,
};
use psys_outlets::{
    BoxFuture, Cancel,
    budget::Completion,
    model::{Answering, Diagnostic},
    usage::{Measurement, merge},
    wire,
};
use psys_types::{Format, ModelError, Piece, Receipt, Request, Stop, Usage, Wire};
use reqwest::{Client, Response, Url, header::HeaderValue};
use std::{
    collections::{BTreeMap, VecDeque},
    net::IpAddr,
    path::PathBuf,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

/// Fixed texts a host may show.
const ADDRESS: &str = "The hub address must use HTTPS, or HTTP to a private IP address or a Tailscale name. Workers never reach a hub over the public internet.";
const CERTIFICATE: &str = "The hub certificate file cannot be used.";
const UNREACHABLE: &str =
    "The hub did not answer. Check that it runs and that this computer is on its private network.";
const TOKEN: &str =
    "The hub does not accept this worker token. It may have expired or been revoked.";
const ROUTE: &str = "The hub does not offer this route or account to this worker token.";
const MODEL: &str = "The hub does not offer this model to this worker token.";
const FORMAT: &str = "PSYCHE_FORMAT differs from the format of this hub route.";
const BUDGET: &str = "This worker token has no budget left on the hub.";
const PROTOCOL: &str = "The hub refused the request. Hub and worker may be different versions.";
const LOST: &str = "The connection to the hub broke while an answer was on its way. The outcome is unknown, so the request was not sent again.";

const CONNECTION: &str = "The connection to the hub failed.";
const STOPPED: &str = "The hub reported a temporary failure.";

/// Recheck a failure against the fixed texts before displaying it.
pub(super) fn hub_diagnostic(reason: &str) -> Option<Diagnostic> {
    [
        ADDRESS,
        CERTIFICATE,
        UNREACHABLE,
        TOKEN,
        ROUTE,
        MODEL,
        FORMAT,
        BUDGET,
        PROTOCOL,
        LOST,
    ]
    .into_iter()
    .find(|text| *text == reason)
    .map(|text| Diagnostic {
        text,
        resumes: None,
    })
}

fn fatal(reason: &str) -> ModelError {
    ModelError::Fatal(reason.into())
}

/// How long the hub may stay silent. It sends a ping every 15 seconds.
const SILENCE: Duration = Duration::from_secs(PING_SECONDS * 4);
/// How long a short question to the hub may take.
const QUESTION: Duration = Duration::from_secs(5);
/// Waits between questions about a broken attempt, in milliseconds.
const CHECKS: [u64; 7] = [0, 250, 500, 1000, 2000, 3000, 4000];

/// Where a worker finds its hub. It has no `Debug`, because it holds the token.
#[derive(Clone, PartialEq, Eq)]
pub struct HubConnection {
    pub url: String,
    pub token: String,
    /// The hub's own certificate authority, as a PEM file.
    pub authority: Option<PathBuf>,
}

/// Plain HTTP is for addresses that a private overlay network can encrypt. The
/// hub itself refuses to serve anything else without TLS.
fn private(url: &Url) -> bool {
    let host = url.host_str().unwrap_or_default();
    let address = host.trim_start_matches('[').trim_end_matches(']').parse();
    match address {
        Ok(IpAddr::V4(ip)) => {
            ip.is_private() || (ip.octets()[0] == 100 && ip.octets()[1] >> 6 == 1)
        }
        Ok(IpAddr::V6(ip)) => ip.is_unique_local(),
        Err(_) => host.trim_end_matches('.').ends_with(".ts.net"),
    }
}

/// An open connection to a hub.
#[derive(Clone)]
struct Line {
    client: Client,
    base: String,
    key: HeaderValue,
}

impl HubConnection {
    fn open(&self) -> Result<Line, ModelError> {
        let base = self.url.trim_end_matches('/').to_owned();
        let url = Url::parse(&base).map_err(|_| fatal(ADDRESS))?;
        let reachable = match url.scheme() {
            "https" => true,
            "http" => loopback(&url) || private(&url),
            _ => false,
        };
        let plain = url.query().is_none()
            && url.fragment().is_none()
            && url.username().is_empty()
            && url.password().is_none();
        if !reachable || !plain {
            return Err(fatal(ADDRESS));
        }
        let mut key =
            HeaderValue::from_str(&format!("Bearer {}", self.token)).map_err(|_| fatal(TOKEN))?;
        key.set_sensitive(true);
        let mut client = hub_client().ok_or_else(|| fatal(PROTOCOL))?;
        if let Some(file) = &self.authority {
            let pem = std::fs::read(file).map_err(|_| fatal(CERTIFICATE))?;
            let authority = reqwest::Certificate::from_pem(&pem).map_err(|_| fatal(CERTIFICATE))?;
            client = client.add_root_certificate(authority);
        }
        let client = client
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(SILENCE)
            // The hub closes idle connections after a minute.
            .pool_idle_timeout(Duration::from_secs(30))
            .timeout(MAX_ATTEMPT + SILENCE)
            .build()
            .map_err(|_| fatal(CERTIFICATE))?;
        Ok(Line { client, base, key })
    }

    /// Ask the hub what this token may use.
    ///
    /// # Errors
    /// Fails if the address is not private, or the hub does not answer or does
    /// not accept the token.
    pub async fn routes(&self) -> Result<Vec<Route>, ModelError> {
        let line = self.open()?;
        let url = format!("{}{ROUTES}", line.base);
        let request = line.client.get(url).header("authorization", &line.key);
        let response = request
            .timeout(QUESTION * 2)
            .send()
            .await
            .map_err(|_| fatal(UNREACHABLE))?;
        match response.status().as_u16() {
            200 => {
                let body = response.bytes().await.map_err(|_| fatal(UNREACHABLE))?;
                let routes: Routes = serde_json::from_slice(&body).map_err(|_| fatal(PROTOCOL))?;
                Ok(routes.routes)
            }
            401 => Err(fatal(TOKEN)),
            _ => Err(fatal(PROTOCOL)),
        }
    }

    /// The hub's record of one attempt. `None` if it never accepted it.
    ///
    /// # Errors
    /// Fails if the hub gives no definite answer.
    pub async fn record(&self, attempt: &str) -> Result<Option<Record>, ModelError> {
        self.open()?.ask(reqwest::Method::GET, attempt).await
    }

    /// Stop an attempt and read its record.
    ///
    /// # Errors
    /// Fails if the hub gives no definite answer.
    pub async fn stop(&self, attempt: &str) -> Result<Option<Record>, ModelError> {
        self.open()?.ask(reqwest::Method::DELETE, attempt).await
    }
}

impl Line {
    async fn ask(
        &self,
        method: reqwest::Method,
        attempt: &str,
    ) -> Result<Option<Record>, ModelError> {
        let url = format!("{}{ATTEMPTS}/{attempt}", self.base);
        let request = self.client.request(method, url);
        let response = request
            .header("authorization", &self.key)
            .timeout(QUESTION)
            .send()
            .await
            .map_err(|_| later())?;
        match response.status().as_u16() {
            200 => {
                let body = response.bytes().await.map_err(|_| later())?;
                serde_json::from_slice(&body)
                    .map(Some)
                    .map_err(|_| malformed())
            }
            // Another service can answer 404 as well. Believe only the hub.
            404 => match refused(response).await {
                Some(answer) if answer.error == Refusal::NotFound => Ok(None),
                _ => Err(later()),
            },
            _ => Err(later()),
        }
    }

    /// Find out what became of an attempt whose stream broke off. `None` if
    /// the hub cannot say, `Some(None)` if it never saw the attempt.
    async fn settle(&self, attempt: &str) -> Option<Option<Record>> {
        let mut absent = false;
        for (tried, wait) in CHECKS.into_iter().enumerate() {
            tokio::time::sleep(Duration::from_millis(wait)).await;
            // The hub notices a closed stream by itself. Insist if it does not.
            let method = if tried < 2 {
                reqwest::Method::GET
            } else {
                reqwest::Method::DELETE
            };
            match self.ask(method, attempt).await {
                Ok(Some(record)) if record.state != State::Running => return Some(Some(record)),
                // A request still on its way could be accepted a moment later.
                Ok(None) if absent => return Some(None),
                Ok(None) => absent = true,
                Ok(Some(_)) | Err(_) => absent = false,
            }
        }
        None
    }
}

async fn refused(mut response: Response) -> Option<Refused> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if bytes.len() + chunk.len() > 65536 {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).ok()
}

/// One route of a hub, as a session uses it.
pub(super) struct Hub {
    line: Line,
    route: Route,
    /// Who answered each model last, for a hub that restarts.
    last: Mutex<BTreeMap<String, String>>,
}

impl Gateway {
    /// Send through a hub, on a route that [`HubConnection::routes`] returned.
    ///
    /// # Errors
    /// Fails if the address, token or certificate cannot be used.
    pub fn open_hub(
        connection: &HubConnection,
        route: &Route,
        affinity: String,
        clock: Arc<dyn Clock>,
        emit: impl Fn(Measurement) + Send + Sync + 'static,
    ) -> Result<Self, ModelError> {
        let recorder = Recorder {
            witness: None,
            clock,
            emit: Arc::new(emit),
        };
        let hub = Hub {
            line: connection.open()?,
            route: route.clone(),
            last: Mutex::default(),
        };
        let format = route.format.into();
        let carrier = Carrier::Hub(Arc::new(hub));
        Ok(Self::carried(carrier, format, affinity, recorder))
    }

    /// `ICARUS_BASE_URL` is the hub, `ICARUS_API_KEY` the worker token or a
    /// reference to it, and `RIYA_ACCOUNT` the name of the route.
    pub(super) fn from_hub_settings(
        format: Format,
        affinity: String,
        recorder: Recorder,
        base: &str,
        read: impl Fn(&str) -> Result<String, ModelError>,
    ) -> Result<Self, ModelError> {
        let token = read("ICARUS_API_KEY")?;
        let token = if riya::is_reference(&token) {
            riya::load_key(&token)?
        } else {
            token
        };
        let connection = HubConnection {
            url: base.to_owned(),
            token,
            authority: read("RIYA_HUB_CA").ok().map(PathBuf::from),
        };
        // A token for one route leaves nothing to choose.
        let name = read("RIYA_ACCOUNT").ok();
        let mut routes = wait(connection.routes())?;
        routes.retain(|route| name.as_ref().is_none_or(|name| route.name == *name));
        let route = routes.pop().filter(|_| routes.is_empty());
        let route = route.ok_or_else(|| fatal(ROUTE))?;
        if Format::from(route.format) != format {
            return Err(fatal(FORMAT));
        }
        let emit = recorder.emit.clone();
        Self::open_hub(&connection, &route, affinity, recorder.clock, move |m| {
            emit(m);
        })
    }
}

/// Ask one question before a session opens, like reading a key from the
/// keychain. The caller may already be inside a runtime, so use a thread.
fn wait<T: Send>(
    question: impl Future<Output = Result<T, ModelError>> + Send,
) -> Result<T, ModelError> {
    std::thread::scope(|scope| {
        let asking = scope.spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|_| fatal(UNREACHABLE))?
                .block_on(question)
        });
        asking.join().unwrap_or_else(|_| Err(fatal(UNREACHABLE)))
    })
}

fn identifier() -> Result<String, ModelError> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| fatal(PROTOCOL))?;
    Ok(base16ct::lower::encode_string(&bytes))
}

fn text(bytes: &[u8]) -> Result<String, ModelError> {
    String::from_utf8(bytes.to_vec()).map_err(|_| super::failure::invalid_wire())
}

impl Hub {
    /// Names the route too. One hub offers the same model on several, and what
    /// was verified on one says nothing about another.
    pub fn place(&self) -> String {
        let reader = match &self.route.reader {
            relay::Reader::Direct => "direct",
            relay::Reader::Client => "client",
            relay::Reader::Chat(scope) => scope,
            relay::Reader::ChatGpt => "chatgpt",
        };
        format!("{}/{}/{reader}", self.line.base, self.route.name)
    }

    pub fn reader(&self) -> &relay::Reader {
        &self.route.reader
    }

    fn last(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, String>> {
        self.last.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The journal says who answered before this process started.
    pub fn remember(&self, model: &str, account: &str) {
        self.last()
            .entry(model.to_owned())
            .or_insert_with(|| account.to_owned());
    }

    pub fn encode(
        &self,
        request: &Request,
        format: Format,
        affinity: &str,
        prior: Option<&Receipt>,
    ) -> Result<Wire, ModelError> {
        if self.route.reader == relay::Reader::ChatGpt {
            crate::chatgpt::check_effort(&request.model, &request.effort).map_err(fatal)?;
        }
        self.route.reader.dialect(request, |dialect| {
            wire::encode(request, format, affinity, prior, dialect)
        })
    }

    pub async fn start<'a>(
        &'a self,
        wire: &Wire,
        affinity: &str,
        attempt: SendGuard<'a>,
        cancel: &'a Cancel,
    ) -> Result<Box<dyn Answering + 'a>, ModelError> {
        let bytes = text(&wire.bytes)?;
        let plain = if wire.plain == wire.bytes {
            None
        } else {
            Some(text(&wire.plain)?)
        };
        let body = Attempt {
            attempt_id: identifier()?,
            conversation: affinity.to_owned(),
            route: self.route.name.clone(),
            format: self.route.format,
            previous_account: self.last().get(&attempt.model).cloned(),
            bytes,
            plain,
            ends: wire.ends.clone(),
            marks: wire.marks.clone(),
        };
        let json = serde_json::to_vec(&body).map_err(|_| super::failure::invalid_wire())?;
        let request = self
            .line
            .client
            .post(format!("{}{ATTEMPTS}", self.line.base))
            .header("authorization", &self.line.key)
            .header("content-type", "application/json")
            .header("accept", "text/event-stream")
            .body(json);
        let mut answer = Answer {
            hub: self,
            id: body.attempt_id,
            attempt: Some(attempt),
            response: None,
            cancel,
            frames: Frames::default(),
            ready: VecDeque::new(),
            began: false,
            end: None,
            error: None,
        };
        let sent = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(ModelError::Cancelled),
            sent = request.send() => sent,
        };
        match sent {
            Ok(response) if response.status().is_success() => answer.response = Some(response),
            Ok(response) => {
                let settled = tokio::select! {
                    biased;
                    () = cancel.cancelled() => return Err(ModelError::Cancelled),
                    settled = refused(response) => settled,
                };
                match settled {
                    Some(why) => answer.turned_away(why.error),
                    None => answer.settle().await,
                }
            }
            // Without a connection no byte of the request left.
            Err(error) if error.is_connect() => answer.unsent(later(), CONNECTION),
            Err(_) => answer.settle().await,
        }
        if cancel.is_cancelled() {
            return Err(ModelError::Cancelled);
        }
        Ok(Box::new(answer))
    }
}

struct Answer<'a> {
    hub: &'a Hub,
    id: String,
    attempt: Option<SendGuard<'a>>,
    response: Option<Response>,
    cancel: &'a Cancel,
    frames: Frames,
    ready: VecDeque<Result<Piece, ModelError>>,
    /// Whether part of an answer reached this worker.
    began: bool,
    /// Held back until the receipt confirms them.
    end: Option<Stop>,
    error: Option<ModelError>,
}

impl Answer<'_> {
    /// End an attempt that the hub never sent on.
    fn unsent(&mut self, error: ModelError, reason: &'static str) {
        if let Some(attempt) = &mut self.attempt {
            attempt.usage.input = Some(0);
            attempt.usage.output = Some(0);
            if matches!(error, ModelError::Later { .. }) {
                attempt.retry_reason = Some(reason);
            }
            let usage = attempt.usage.clone();
            self.ready.push_back(Ok(Piece::Usage(usage)));
        }
        self.ready.push_back(Err(error));
    }

    fn turned_away(&mut self, why: Refusal) {
        let error = match why {
            Refusal::Busy | Refusal::Unavailable => ModelError::Later {
                after_ms: Some(BUSY_MS),
            },
            Refusal::Unauthorized => fatal(TOKEN),
            Refusal::RouteNotAllowed => fatal(ROUTE),
            Refusal::ModelNotAllowed => fatal(MODEL),
            Refusal::Budget => fatal(BUDGET),
            Refusal::TooLarge => ModelError::TooLong,
            Refusal::Origin | Refusal::Duplicate | Refusal::Invalid | Refusal::NotFound => {
                fatal(PROTOCOL)
            }
        };
        self.unsent(error, STOPPED);
    }

    /// Ask the hub what became of this attempt after the stream broke off.
    async fn settle(&mut self) {
        self.response = None;
        let found = tokio::select! {
            biased;
            () = self.cancel.cancelled() => {
                self.ready.push_back(Err(ModelError::Cancelled));
                return;
            }
            found = self.hub.line.settle(&self.id) => found,
        };
        match found {
            Some(Some(record)) => {
                let whole = record.state == State::Completed && self.end.is_some();
                if !whole {
                    self.end = None;
                    let lost = self.began || record.began || record.state == State::Unknown;
                    self.error = Some(match record.error.clone().map(ModelError::from) {
                        // The provider's own failure explains itself.
                        Some(error) if !lost && error != ModelError::Cancelled => error,
                        _ if lost => fatal(LOST),
                        // The hub confirms that it ended before any answer.
                        _ => later(),
                    });
                }
                self.finish(record);
            }
            Some(None) if !self.began => self.unsent(later(), CONNECTION),
            _ => self.ready.push_back(Err(fatal(LOST))),
        }
    }

    /// Take over the hub's receipt, then release what it confirms.
    fn finish(&mut self, record: Record) {
        self.response = None;
        let Some(attempt) = &mut self.attempt else {
            return;
        };
        let usage = Usage::from(record.usage);
        if let Some(account) = &usage.account {
            self.hub
                .last()
                .insert(attempt.model.clone(), account.clone());
        }
        attempt.prompt = record.prompt_tokens;
        attempt.thought = record.thinking.into();
        attempt.cost = record.cost_usd;
        attempt.rejected = record.rejected;
        // The core also journals through the streaming outlet.
        if usage != attempt.usage {
            attempt.usage = usage.clone();
            self.ready.push_back(Ok(Piece::Usage(usage)));
        }
        let last = match (self.error.take(), self.end.take()) {
            (Some(error), _) => Err(error),
            (None, Some(stop)) => Ok(Piece::End(stop)),
            // Someone stopped the attempt on the hub.
            (None, None) if self.began => Err(fatal(LOST)),
            (None, None) => Err(later()),
        };
        self.ready.push_back(last);
    }

    fn hear(&mut self, event: Event) {
        let Some(attempt) = &mut self.attempt else {
            return;
        };
        match event {
            Event::Open(_) | Event::Ping => {}
            Event::Piece(piece) => match Piece::from(piece) {
                Piece::End(stop) => self.end = Some(stop),
                Piece::Usage(usage) => {
                    merge(&mut attempt.usage, usage);
                    let usage = attempt.usage.clone();
                    self.ready.push_back(Ok(Piece::Usage(usage)));
                }
                piece => {
                    attempt.received();
                    self.began = true;
                    self.ready.push_back(Ok(piece));
                }
            },
            Event::Error(error) => self.error = Some(error.into()),
            Event::Receipt(record) => self.finish(*record),
        }
    }

    async fn read(&mut self) -> Result<Piece, ModelError> {
        loop {
            if self.cancel.is_cancelled() {
                return Err(ModelError::Cancelled);
            }
            if let Some(ready) = self.ready.pop_front() {
                return ready;
            }
            if let Some(raw) = self.frames.ready.pop_front() {
                match serde_json::from_str(&raw) {
                    Ok(event) => self.hear(event),
                    // It may have been part of the answer. Without it even a
                    // completed receipt confirms nothing.
                    Err(_) => {
                        self.end = None;
                        self.began = true;
                        self.settle().await;
                    }
                }
                continue;
            }
            let Some(response) = &mut self.response else {
                return Err(later());
            };
            let chunk = tokio::select! {
                biased;
                () = self.cancel.cancelled() => return Err(ModelError::Cancelled),
                chunk = response.chunk() => chunk,
            };
            let whole = match chunk {
                Ok(Some(chunk)) => self.frames.feed(&chunk).is_ok(),
                Ok(None) | Err(_) => false,
            };
            if !whole {
                self.settle().await;
            }
        }
    }
}

impl Answering for Answer<'_> {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async {
            self.attempt.as_ref()?;
            let result = self.read().await;
            if !matches!(result, Err(_) | Ok(Piece::End(_))) {
                return Some(result);
            }
            if let Some(attempt) = &mut self.attempt {
                attempt.completion = match &result {
                    Ok(Piece::End(Stop::Done | Stop::Calls)) => Completion::Completed,
                    Err(ModelError::Cancelled) => Completion::Interrupted,
                    _ => Completion::Failed,
                };
                if matches!(
                    result,
                    Err(ModelError::Later { .. } | ModelError::MalformedStream(_))
                        | Ok(Piece::End(Stop::CutOff))
                ) {
                    attempt.retry_reason.get_or_insert(STOPPED);
                }
            }
            // Closing the stream is what tells the hub to stop a cancelled one.
            self.response = None;
            self.attempt = None;
            Some(result)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opens(url: &str) -> bool {
        let connection = HubConnection {
            url: url.into(),
            token: "token".into(),
            authority: None,
        };
        connection.open().is_ok()
    }

    #[test]
    fn plain_http_is_only_for_private_addresses() {
        for url in [
            "http://127.0.0.1:7979",
            "http://localhost:7979/",
            "http://100.101.102.103:7979",
            "http://10.8.0.1:7979",
            "http://[fd7a:115c:a1e0::1]:7979",
            concat!("http://hub.tail1234", ".ts.net:7979"),
            "https://hub.example.com:7979",
        ] {
            assert!(opens(url), "{url}");
        }
        for url in [
            "http://8.8.8.8:7979",
            "http://100.200.0.1:7979",
            "http://[2001:db8::1]:7979",
            "http://hub.example.com",
            "http://ts.net.example.com",
            "https://name:secret@localhost",
            "ftp://127.0.0.1",
            "hub",
        ] {
            assert!(!opens(url), "{url}");
        }
    }
}
