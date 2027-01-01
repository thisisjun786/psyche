// SPDX-License-Identifier: AGPL-3.0-only
use super::{Clock, Recorder, SendGuard};
use crate::budget::{Budget, Permit};
use psys_types::{Format, Receipt, Request};
use std::sync::Arc;
use std::{collections::VecDeque, env, time::Duration};

use psys_outlets::{
    BoxFuture, Cancel,
    budget::{Completion, Task},
    capability::Record,
    media::Reads,
    model::{Answering, Diagnostic, Model, ModelError, Piece, Wire},
    thinking::{self, Protocol},
    usage::{MeasuredModel, Measurement},
    wire::{self, Dialect},
};
use reqwest::{
    Client, ClientBuilder, Response,
    dns::{Addrs, Name, Resolve, Resolving},
    header::{CONTENT_TYPE, HeaderMap, HeaderValue, RETRY_AFTER},
};
use serde_json::Value;

use super::{
    anthropic::Anthropic,
    failure::{
        classify, http_failure, invalid_wire, later, limited, malformed, refusal,
        service_diagnostic, unexplained,
    },
    hub::{Hub, hub_diagnostic},
    responses::{Responses, responses_diagnostic},
    riya::{
        self, Chat, Riya, RiyaReceipt,
        request::{chat_body, effort_body},
    },
    sse::{Frames, MAX_EVENT},
    subscription::{
        self, Direct, Lane, Provider, Serving, Subscription,
        grok::{self, Trouble, direct::Direct as GrokHttp},
        slots::{Ask, Halt, Report, Slot},
        subscription_diagnostic,
    },
};

const CONNECTION: &str = "The connection to the model failed.";
const LOOKUP: &str = "Name lookup for the model gateway failed.";
const ANSWER: &str = "The model returned an invalid or incomplete answer.";
const GATEWAY: &str = "The model gateway reported a temporary failure.";

// Tag lookup errors before the HTTP client wraps them. OS error codes and
// localized resolver messages vary across platforms.
#[derive(Debug)]
struct LookupFailed;
impl std::fmt::Display for LookupFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(LOOKUP)
    }
}
impl std::error::Error for LookupFailed {}

struct Resolver<F>(F);
impl<F, T> Resolve for Resolver<F>
where
    F: Fn(Name) -> T + Send + Sync,
    T: Future<Output = std::io::Result<Addrs>> + Send + 'static,
{
    fn resolve(&self, name: Name) -> Resolving {
        let lookup = (self.0)(name);
        Box::pin(async move { lookup.await.map_err(|_| LookupFailed.into()) })
    }
}

async fn lookup(name: Name) -> std::io::Result<Addrs> {
    let addresses = tokio::net::lookup_host((name.as_str().to_owned(), 0)).await?;
    Ok(Box::new(addresses))
}

// Allow long reasoning, but bound both stalls and a stream of heartbeats.
pub(super) const SILENCE: Duration = Duration::from_secs(300);
pub(super) const MAX_ATTEMPT: Duration = Duration::from_secs(2 * 60 * 60);

pub(crate) fn loopback(url: &reqwest::Url) -> bool {
    // Decide from the normalized URL before DNS. A remote name can resolve
    // differently between requests and must keep the system proxy rules.
    let host = url.host_str().unwrap_or_default();
    matches!(host, "localhost" | "localhost." | "[::1]")
        || host
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// A proxy named in the environment would receive a hub's token and every
/// conversation, so requests to a hub never take one.
pub(super) fn hub_client() -> Option<ClientBuilder> {
    prepared(ClientBuilder::default().no_proxy())
}

fn gateway_client(url: &reqwest::Url) -> ClientBuilder {
    let client = ClientBuilder::default();
    if loopback(url) {
        client.no_proxy()
    } else {
        client
    }
}

pub(crate) fn http_client(url: &reqwest::Url) -> Option<ClientBuilder> {
    prepared(gateway_client(url))
}

fn prepared(client: ClientBuilder) -> Option<ClientBuilder> {
    if rustls::crypto::CryptoProvider::get_default().is_none()
        && rustls::crypto::aws_lc_rs::default_provider()
            .install_default()
            .is_err()
        && rustls::crypto::CryptoProvider::get_default().is_none()
    {
        return None;
    }
    Some(
        client
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never()),
    )
}
#[cfg(test)]
mod tests;

/// One provider connection chosen by the host instead of `ICARUS_*`.
/// It has no `Debug`, because it holds the key.
#[derive(Clone, PartialEq, Eq)]
pub struct Connection {
    pub protocol: Protocol,
    /// The API root, with or without a final `/v1`.
    pub url: String,
    /// The key. For Chat Completions also an absolute `RIYA_FILE:` or a
    /// `RIYA_KEYCHAIN:` reference.
    pub key: String,
    /// A public label for the key, recorded in Chat Completions receipts.
    pub account: String,
}

/// How a request leaves this process.
#[derive(Clone)]
pub(super) enum Carrier {
    Http(Http),
    /// An official client that runs on a sign-in of this computer.
    Subscription(Arc<Lane>),
    /// Straight to the provider, on a sign-in of this computer.
    Direct(Arc<Direct>),
    /// Grok over HTTP, with the product's own OAuth client.
    Grok(Http, Arc<GrokHttp>),
    /// Through a hub on the private network, which holds every sign-in.
    Hub(Arc<Hub>),
}

#[derive(Clone)]
pub(super) struct Http {
    pub client: Client,
    pub url: String,
    pub key: HeaderValue,
    pub riya: Option<Riya>,
    /// What this host needs to know about its client.
    pub headers: HeaderMap,
}

#[derive(Clone)]
pub struct Gateway {
    budget: Option<(Arc<Budget>, Task, String)>,
    /// The records of the models this route may use. `None` checks nothing.
    pub(super) verified: Option<Arc<Vec<Arc<Record>>>>,
    /// A probe asks the provider even for what its documents rule out.
    pub(super) trial: bool,
    pub(crate) previous: Option<Receipt>,
    pub(super) recorder: Recorder,
    pub(super) carrier: Carrier,
    pub(crate) format: Format,
    pub(crate) affinity: String,
    /// The host's name for this connection, written beside every count.
    route: Option<Arc<str>>,
}

/// Writes the name of the connection on the counts of an answer.
struct Named<'a> {
    answer: Box<dyn Answering + 'a>,
    route: Arc<str>,
}

impl Answering for Named<'_> {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async {
            let mut piece = self.answer.next().await;
            if let Some(Ok(Piece::Usage(usage))) = &mut piece {
                usage.route = Some(self.route.to_string());
            }
            piece
        })
    }
}

impl Model for Gateway {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        self.wire_after(request, self.previous.as_ref())
    }
    fn wire_after(&self, request: &Request, prior: Option<&Receipt>) -> Result<Wire, ModelError> {
        // A reopened session stays on the sign-in that already knows it.
        let slots = match &self.carrier {
            Carrier::Http(_) => None,
            Carrier::Hub(hub) => {
                if let Some(account) = prior.and_then(|prior| prior.account.as_deref()) {
                    hub.remember(&request.model, account);
                }
                None
            }
            Carrier::Subscription(lane) => Some(&lane.slots),
            Carrier::Direct(lane) => Some(&lane.slots),
            Carrier::Grok(_, direct) => Some(&direct.slots),
        };
        if let Some(slots) = slots
            && let Some(account) = prior.and_then(|prior| prior.account.as_deref())
        {
            slots.remember(&request.model, account);
        }
        if let Carrier::Hub(hub) = &self.carrier {
            let wire = hub.encode(request, self.format, &self.affinity, prior)?;
            self.admits(&wire)?;
            return Ok(wire);
        }
        let tag;
        let dialect = match &self.carrier {
            Carrier::Http(Http {
                riya: Some(route), ..
            })
            | Carrier::Grok(
                Http {
                    riya: Some(route), ..
                },
                _,
            ) => Dialect::Chat(&route.provider),
            Carrier::Http(_) => Dialect::Direct,
            Carrier::Grok(..) | Carrier::Subscription(_) | Carrier::Hub(_) => Dialect::Client,
            Carrier::Direct(lane) => {
                crate::chatgpt::check_effort(&request.model, &request.effort)
                    .map_err(|reason| ModelError::Fatal(reason.into()))?;
                tag = lane.tag(&request.model);
                Dialect::ChatGpt(&tag)
            }
        };
        self.known(&request.model, &request.effort, request.thinking.as_ref())?;
        let wire = wire::encode(request, self.format, &self.affinity, prior, dialect)?;
        self.admits(&wire)?;
        Ok(wire)
    }
    fn reads(&self, model: &str) -> Reads {
        self.reading(model)
    }
    fn diagnostic(&self, error: &ModelError) -> Option<Diagnostic> {
        match error {
            ModelError::Fatal(reason) => super::probe::diagnostic(reason)
                .or_else(|| service_diagnostic(reason))
                .or_else(|| hub_diagnostic(reason))
                .or_else(|| subscription_diagnostic(reason)),
            ModelError::Refused(reason) => Some(refusal(reason)),
            error => responses_diagnostic(error).map(|text| Diagnostic {
                text,
                resumes: None,
            }),
        }
    }
    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async move {
            let answer = self.start(wire, cancel).await?;
            Ok(match self.route.clone() {
                Some(route) => Box::new(Named { answer, route }) as Box<dyn Answering>,
                None => answer,
            })
        })
    }
}

impl MeasuredModel for Gateway {
    fn observed(&self, emit: Arc<dyn Fn(Measurement) + Send + Sync>) -> Arc<dyn Model> {
        Arc::new(self.with_observer(move |measurement| emit(measurement)))
    }
}

impl Gateway {
    /// Open a subscription chosen by the host. This starts no process and
    /// reads no credential. Clones share the running clients.
    ///
    /// # Errors
    /// Fails if a sign-in is invalid or the official client is not installed.
    pub fn open_subscription(
        settings: &Subscription,
        affinity: String,
        clock: Arc<dyn Clock>,
        emit: impl Fn(Measurement) + Send + Sync + 'static,
    ) -> Result<Self, ModelError> {
        if settings.provider == Provider::GrokDirect {
            let direct = Arc::new(GrokHttp::open(settings)?);
            let (url, route) = GrokHttp::route(settings)?;
            let recorder = Recorder {
                witness: None,
                clock,
                emit: Arc::new(emit),
            };
            // Each request brings its own bearer in place of this value.
            let mut gateway = Self::open(
                Format::Responses,
                affinity,
                (&url, "sign-in"),
                recorder,
                Some(route),
            )?;
            if let Carrier::Http(http) = gateway.carrier {
                gateway.carrier = Carrier::Grok(http, direct);
            }
            return Ok(gateway);
        }
        let carrier = match settings.provider {
            Provider::Claude
            | Provider::Codex
            | Provider::Grok
            | Provider::GrokDirect
            | Provider::Antigravity => Carrier::Subscription(Arc::new(Lane::open(settings)?)),
            Provider::ChatGpt => Carrier::Direct(Arc::new(subscription::direct(settings)?)),
        };
        Ok(Self {
            budget: None,
            verified: None,
            trial: false,
            previous: None,
            route: None,
            carrier,
            format: settings.provider.protocol().format(),
            affinity,
            recorder: Recorder {
                witness: None,
                clock,
                emit: Arc::new(emit),
            },
        })
    }

    #[cfg(test)]
    pub(in crate::live) fn direct(
        lane: Direct,
        clock: Arc<dyn Clock>,
        emit: impl Fn(Measurement) + Send + Sync + 'static,
    ) -> Self {
        Self {
            budget: None,
            verified: None,
            trial: false,
            previous: None,
            route: None,
            carrier: Carrier::Direct(Arc::new(lane)),
            format: Format::Responses,
            affinity: "same".into(),
            recorder: Recorder {
                witness: None,
                clock,
                emit: Arc::new(emit),
            },
        }
    }

    /// Name this connection in every receipt. The host chooses the name.
    #[must_use]
    pub fn named(mut self, route: &str) -> Self {
        self.route = Some(route.into());
        self
    }

    /// Pin the route supplied by the core. Rebinding an engine's journal
    /// observer must never remove admission checks or accounting.
    pub fn metered(&self, budget: Arc<Budget>, task: Task, model: &str) -> Self {
        let mut route = self.clone();
        route.budget = Some((budget, task, model.to_owned()));
        route
    }

    /// Use the previous distinct request, never another attempt of this one.
    pub fn with_previous(mut self, previous: Option<Receipt>) -> Self {
        self.previous = previous;
        self
    }
    /// Bind the caller's journal sink to this attempt while sharing the same HTTP pool.
    pub fn with_observer(&self, emit: impl Fn(Measurement) + Send + Sync + 'static) -> Self {
        let mut route = self.clone();
        route.recorder.emit = match self.route.clone() {
            Some(name) => Arc::new(move |mut measurement: Measurement| {
                measurement.usage.route = Some(name.to_string());
                emit(measurement);
            }),
            None => Arc::new(emit),
        };
        route
    }
    /// Open a connection chosen by the host. No environment setting applies.
    pub fn open_connection(
        connection: &Connection,
        affinity: String,
        clock: Arc<dyn Clock>,
        emit: impl Fn(Measurement) + Send + Sync + 'static,
    ) -> Result<Self, ModelError> {
        let recorder = Recorder {
            witness: None,
            clock,
            emit: Arc::new(emit),
        };
        let format = connection.protocol.format();
        let (url, reference) = (&connection.url, riya::is_reference(&connection.key));
        if connection.protocol != Protocol::Chat {
            if reference {
                return Err(ModelError::Fatal("Invalid model configuration".into()));
            }
            return Self::open(format, affinity, (url, &connection.key), recorder, None);
        }
        let key = if reference {
            riya::load_key(&connection.key)?
        } else {
            connection.key.clone()
        };
        let route = Self::chat_route(url, connection.account.clone(), &key)?;
        Self::open(format, affinity, (url, &key), recorder, Some(route))
    }

    /// Chat Completions on Stencil Cloud, which wants to know its client and
    /// may leave the maker out of a model's name.
    pub(crate) fn open_stencil(
        connection: &Connection,
        affinity: String,
        clock: Arc<dyn Clock>,
        emit: impl Fn(Measurement) + Send + Sync + 'static,
    ) -> Result<Self, ModelError> {
        let mut gateway = Self::open_connection(connection, affinity, clock, emit)?;
        if let Carrier::Http(http) = &mut gateway.carrier {
            http.headers = crate::stencil::headers("text/event-stream, application/json");
            if let Some(riya) = &mut http.riya {
                riya.stencil = true;
            }
        }
        Ok(gateway)
    }

    /// Chat Completions on CoralBricks. `rest` learns when the service is away.
    pub(crate) fn open_coral(
        connection: &Connection,
        rest: crate::stencil::Rest,
        affinity: String,
        clock: Arc<dyn Clock>,
        emit: impl Fn(Measurement) + Send + Sync + 'static,
    ) -> Result<Self, ModelError> {
        let mut gateway = Self::open_connection(connection, affinity, clock, emit)?;
        if let Carrier::Http(http) = &mut gateway.carrier
            && let Some(riya) = &mut http.riya
        {
            riya.effort_only = true;
            riya.rest = Some(rest);
        }
        Ok(gateway)
    }

    fn chat_route(base: &str, account: String, key: &str) -> Result<Riya, ModelError> {
        if key.is_empty() {
            return Err(ModelError::Fatal("Invalid Rhea route".into()));
        }
        Ok(Riya::new(base, account))
    }

    /// The base is the API root, with or without a final `/v1`, or the root of
    /// Google's Chat Completions endpoint, which ends in `/v1beta/openai`.
    pub fn from_env(
        format: Format,
        affinity: String,
        clock: Arc<dyn Clock>,
        emit: impl Fn(Measurement) + Send + Sync + 'static,
    ) -> Result<Self, ModelError> {
        Self::from_settings(
            format,
            affinity,
            Recorder {
                witness: None,
                clock,
                emit: Arc::new(emit),
            },
            |name| env::var_os(name),
        )
    }

    /// A hub's route carries its own place to send to and its own reader.
    pub(super) fn carried(
        carrier: Carrier,
        format: Format,
        affinity: String,
        recorder: Recorder,
    ) -> Self {
        Self {
            budget: None,
            verified: None,
            trial: false,
            previous: None,
            route: None,
            carrier,
            format,
            affinity,
            recorder,
        }
    }

    fn from_settings(
        format: Format,
        affinity: String,
        recorder: Recorder,
        lookup: impl Fn(&str) -> Option<std::ffi::OsString>,
    ) -> Result<Self, ModelError> {
        let read = |name: &str| {
            lookup(name)
                .and_then(|s| s.into_string().ok())
                .filter(|s| !s.trim().is_empty() && !s.contains(char::is_control))
                .ok_or_else(|| ModelError::Fatal(format!("Missing or invalid {name}")))
        };
        let base = read("ICARUS_BASE_URL")?;
        let selection = lookup("PSYCHE_GATEWAY").unwrap_or_else(|| "external".into());
        if selection == "hub" {
            return Self::from_hub_settings(format, affinity, recorder, &base, read);
        }
        let built_in = matches!(selection.to_str(), Some("RIYA" | "riya"));
        // Only an unset key falls back to the account's own keychain entry.
        let credential = if built_in && lookup("ICARUS_API_KEY").is_none() {
            riya::keychain::Entry::for_account(&read("RIYA_ACCOUNT")?)
                .map_err(|why| ModelError::Fatal(format!("Invalid Rhea key: {why}")))?
                .reference()
        } else {
            read("ICARUS_API_KEY")?
        };
        let (key, riya) = match (selection.to_str(), riya::is_reference(&credential)) {
            (Some("external"), false) => (credential, None),
            (Some("RIYA" | "riya"), true) if format == Format::Responses => {
                let account = read("RIYA_ACCOUNT")?;
                let key = riya::load_key(&credential)?;
                let route = Self::chat_route(&base, account, &key)?;
                (key, Some(route))
            }
            // Name the setting to change, and never repeat the credential.
            (selected, reference) => {
                let why = match (selected, reference) {
                    (Some("RIYA" | "riya"), true) => {
                        "PSYCHE_GATEWAY=RIYA needs PSYCHE_FORMAT=openai-responses"
                    }
                    (Some("RIYA" | "riya"), false) => {
                        "ICARUS_API_KEY holds a key itself, but PSYCHE_GATEWAY=RIYA takes a \
                         reference to one. Save the key in a file and set \
                         ICARUS_API_KEY=RIYA_FILE:/absolute/path, or store it with \
                         `psyche key set ACCOUNT`, set RIYA_ACCOUNT=ACCOUNT and unset ICARUS_API_KEY"
                    }
                    (Some("external"), true) => {
                        "ICARUS_API_KEY is a Rhea key reference. Set PSYCHE_GATEWAY=RIYA to use \
                         it, or give the external gateway its own key"
                    }
                    _ => "PSYCHE_GATEWAY must be external, RIYA, hub or a supported subscription",
                };
                return Err(ModelError::Fatal(why.into()));
            }
        };
        Self::open(format, affinity, (&base, &key), recorder, riya)
    }

    /// Bind a nonblocking, per-attempt core sink for RIYA's extended accounting.
    /// The ordinary measurement observer remains active for existing journals.
    pub fn with_riya_receipts(
        mut self,
        emit: impl Fn(RiyaReceipt) + Send + Sync + 'static,
    ) -> Self {
        if let Carrier::Http(Http {
            riya: Some(riya), ..
        })
        | Carrier::Grok(
            Http {
                riya: Some(riya), ..
            },
            _,
        ) = &mut self.carrier
        {
            riya.emit = Some(Arc::new(emit));
        }
        self
    }

    fn open(
        format: Format,
        affinity: String,
        (root, secret): (&str, &str),
        recorder: Recorder,
        riya: Option<Riya>,
    ) -> Result<Self, ModelError> {
        let invalid = || ModelError::Fatal("Invalid model configuration".into());
        let base = root.trim_end_matches('/');
        let base = base.strip_suffix("/v1").unwrap_or(base);
        let (path, prefix) = match format {
            Format::Messages => ("messages", ""),
            Format::Responses if riya.is_some() => ("chat/completions", "Bearer "),
            Format::Responses => ("responses", "Bearer "),
        };
        let url = match &riya {
            Some(_) if riya::is_google(base) => format!("{base}/{path}"),
            _ => format!("{base}/v1/{path}"),
        };
        let parsed = reqwest::Url::parse(&url).map_err(|_| invalid())?;
        if !matches!(parsed.scheme(), "https" | "http")
            || (riya.is_some() && parsed.scheme() == "http" && !loopback(&parsed))
            || parsed.query().is_some()
            || parsed.fragment().is_some()
            || !parsed.username().is_empty()
            || parsed.password().is_some()
        {
            return Err(invalid());
        }
        let mut key = HeaderValue::from_str(&format!("{prefix}{secret}")).map_err(|_| invalid())?;
        key.set_sensitive(true);
        let client = http(&parsed)?;
        Ok(Self {
            budget: None,
            verified: None,
            trial: false,
            previous: None,
            route: None,
            carrier: Carrier::Http(Http {
                client,
                url,
                key,
                riya,
                headers: HeaderMap::new(),
            }),
            format,
            affinity,
            recorder,
        })
    }

    /// Without a record, the provider's documents are the best knowledge.
    fn known(
        &self,
        model: &str,
        effort: &str,
        object: Option<&psys_types::Json>,
    ) -> Result<(), ModelError> {
        if matches!(self.carrier, Carrier::Http(_))
            && self.format == Format::Messages
            && self.verified.is_none()
            && !self.trial
        {
            thinking::check_claude(model, effort, object)
                .map_err(|reason| ModelError::Fatal(reason.into()))?;
        }
        Ok(())
    }

    pub(super) fn admit(&self, cancel: &Cancel) -> Result<Option<Permit>, ModelError> {
        let Some((budget, task, _)) = &self.budget else {
            return Ok(None);
        };
        if cancel.is_cancelled() {
            return Err(ModelError::Cancelled);
        }
        budget
            .begin(*task)
            .map(Some)
            .map_err(ModelError::BudgetDeferred)
    }

    pub(crate) async fn start<'a>(
        &'a self,
        wire: &Wire,
        cancel: &'a Cancel,
    ) -> Result<Box<dyn Answering + 'a>, ModelError> {
        // Again before any connection, client or budget: these bytes may come
        // from another encoder.
        self.admits(wire)?;
        #[derive(serde::Deserialize)]
        struct Header<'a> {
            model: String,
            #[serde(borrow, default)]
            thinking: Option<&'a serde_json::value::RawValue>,
        }
        let Header { model, thinking } =
            serde_json::from_slice(&wire.bytes).map_err(|_| invalid_wire())?;
        self.known(
            &model,
            "",
            thinking
                .map(|raw| psys_types::Json(raw.get().into()))
                .as_ref(),
        )?;
        if wire.ends.last().is_some_and(|&end| end > wire.plain.len()) {
            return Err(invalid_wire());
        }
        // Foreground requests replay the core's latest durable model choice.
        if let Some((_, task, expected)) = &self.budget
            && *task != Task::Foreground
            && expected != &model
        {
            return Err(ModelError::Fatal(
                "Model differs from the core route".into(),
            ));
        }
        let http = match &self.carrier {
            Carrier::Http(http) => http,
            Carrier::Subscription(lane) => {
                let permit = self.admit(cancel)?;
                let mut attempt = self.recorder.start(model, self.format, cancel);
                attempt.permit = permit;
                return subscription::start(lane, &wire.plain, attempt, cancel).await;
            }
            Carrier::Direct(lane) => return self.start_direct(lane, wire, model, cancel).await,
            Carrier::Hub(hub) => {
                let permit = self.admit(cancel)?;
                let mut attempt = self.recorder.start(model, self.format, cancel);
                attempt.permit = permit;
                return hub.start(wire, &self.affinity, attempt, cancel).await;
            }
            Carrier::Grok(http, direct) => {
                return self.start_grok(http, direct, wire, model, cancel).await;
            }
        };
        let affinity = self.affinity.as_str();
        let request = http
            .client
            .post(&http.url)
            .header("content-type", "application/json")
            .header("accept", "text/event-stream")
            .headers(http.headers.clone());
        let (request, decoder) = match (&http.riya, self.format) {
            (Some(route), _) => {
                if model.contains(char::is_control) {
                    return Err(ModelError::Fatal("Invalid Rhea request".into()));
                }
                let body = match route.effort_only {
                    true => effort_body(wire)?,
                    false => chat_body(wire)?,
                };
                (
                    request.header("authorization", &http.key).body(body),
                    Decoder::Chat(Chat::default()),
                )
            }
            (None, Format::Messages) => (
                request
                    .header("x-api-key", &http.key)
                    .header("anthropic-version", "2023-06-01")
                    .header("x-session-affinity", affinity)
                    .body(wire.bytes.clone()),
                Decoder::Messages(Box::new(Anthropic::new(model.clone()))),
            ),
            (None, Format::Responses) => (
                request
                    .header("authorization", &http.key)
                    .header("session_id", affinity)
                    .header("x-client-request-id", affinity)
                    .body(wire.bytes.clone()),
                Decoder::Responses(Box::new(Responses::new(model.clone()))),
            ),
        };
        let deadline = tokio::time::Instant::now() + MAX_ATTEMPT;
        let permit = self.admit(cancel)?;
        let mut attempt = self.recorder.start(model, self.format, cancel);
        attempt.permit = permit;
        if let Some(route) = &http.riya {
            attempt.bind_riya(route);
        }
        let response = match attempt.dispatch(cancel, request).await {
            Ok(response) => response,
            Err(error) => return unanswered(attempt, cancel, error),
        };
        // The core also journals through the streaming outlet. Name the route
        // before anything in the answer can fail.
        let mut pieces = VecDeque::new();
        if attempt.usage != psys_types::Usage::default() {
            pieces.push_back(Piece::Usage(attempt.usage.clone()));
        }
        Ok(Box::new(Answer {
            deadline,
            incoming: Incoming::of(&decoder, Some(&response)),
            attempt: Some(attempt),
            response: Some(response),
            cancel,
            decoder,
            pieces,
            pending_error: None,
            grok: None,
        }))
    }

    async fn start_direct<'a>(
        &'a self,
        lane: &'a Direct,
        wire: &Wire,
        model: String,
        cancel: &'a Cancel,
    ) -> Result<Box<dyn Answering + 'a>, ModelError> {
        let deadline = tokio::time::Instant::now() + MAX_ATTEMPT;
        let permit = self.admit(cancel)?;
        let mut attempt = self.recorder.start(model.clone(), self.format, cancel);
        attempt.permit = permit;
        let served = lane
            .send(
                &wire.bytes,
                &model,
                &self.affinity,
                cancel,
                &mut attempt.usage,
                &mut attempt.retry_reason,
            )
            .await;
        let served = match served {
            Ok((served, seat)) => {
                attempt.seat = Some(seat);
                served
            }
            Err(error) => {
                attempt.rejected = matches!(error, ModelError::TooLong | ModelError::Refused(_));
                match error {
                    ModelError::Cancelled => {}
                    ModelError::Later { .. } => {
                        attempt.retry_reason.get_or_insert(GATEWAY);
                    }
                    _ => {
                        // Every sign-in refused, so none of them used anything.
                        attempt.usage.input = Some(0);
                        attempt.usage.output = Some(0);
                    }
                }
                return unanswered(attempt, cancel, error);
            }
        };
        let label = served.slot.account.clone();
        let decoder =
            Decoder::Responses(Box::new(Responses::subscription(model, label, served.tag)));
        attempt.served = Some(Serving {
            lane,
            slot: served.slot,
            owner: served.owner,
            headers: served.response.headers().clone(),
        });
        Ok(Box::new(Answer {
            deadline,
            incoming: Incoming::of(&decoder, Some(&served.response)),
            attempt: Some(attempt),
            response: Some(served.response),
            cancel,
            decoder,
            pieces: VecDeque::new(),
            pending_error: None,
            grok: None,
        }))
    }

    async fn start_grok<'a>(
        &'a self,
        http: &'a Http,
        direct: &'a GrokHttp,
        wire: &Wire,
        model: String,
        cancel: &'a Cancel,
    ) -> Result<Box<dyn Answering + 'a>, ModelError> {
        let deadline = tokio::time::Instant::now() + MAX_ATTEMPT;
        let permit = self.admit(cancel)?;
        let mut attempt = self.recorder.start(model.clone(), self.format, cancel);
        attempt.permit = permit;
        if let Some(route) = &http.riya {
            attempt.bind_riya(route);
        }
        let mut account = None;
        let reached = {
            let opening = Opening {
                http,
                direct,
                wire,
                cancel,
                attempt: tokio::sync::Mutex::new(&mut attempt),
            };
            let slots = &direct.slots;
            slots.serve(&model, None, &mut account, &opening).await
        };
        attempt.usage.account = account;
        let response = match reached {
            Ok((reached, seat)) => {
                attempt.seat = Some(seat);
                reached
            }
            // No account had a free place, so nothing was sent.
            Err(error @ ModelError::BudgetDeferred(_)) => {
                attempt.usage.input = Some(0);
                attempt.usage.output = Some(0);
                return unanswered(attempt, cancel, error);
            }
            Err(error) => return unanswered(attempt, cancel, error),
        };
        Ok(Box::new(Answer {
            deadline,
            attempt: Some(attempt),
            response: Some(response),
            cancel,
            decoder: Decoder::Chat(Chat::default()),
            incoming: Incoming::Events(Frames::default()),
            pieces: VecDeque::new(),
            pending_error: None,
            grok: Some(direct),
        }))
    }
}

/// End a send that no answer followed. The core also journals through the
/// streaming outlet, so deliver what was observed before the error.
fn unanswered<'a>(
    mut attempt: SendGuard<'a>,
    cancel: &'a Cancel,
    error: ModelError,
) -> Result<Box<dyn Answering + 'a>, ModelError> {
    if error == ModelError::Cancelled {
        return Err(error);
    }
    attempt.completion = Completion::Failed;
    let usage = &mut attempt.usage;
    if usage.failure.is_some_and(|failure| failure.declined) {
        attempt.rejected = true;
        for count in [
            &mut usage.input,
            &mut usage.cache_read,
            &mut usage.cache_write,
            &mut usage.output,
        ] {
            count.get_or_insert(0);
        }
    }
    if *usage == psys_types::Usage::default() {
        return Err(error);
    }
    Ok(Box::new(Answer {
        deadline: tokio::time::Instant::now() + MAX_ATTEMPT,
        pieces: VecDeque::from([Piece::Usage(usage.clone())]),
        decoder: Decoder::Responses(Box::new(Responses::new(attempt.model.clone()))),
        incoming: Incoming::Events(Frames::default()),
        attempt: Some(attempt),
        response: None,
        cancel,
        pending_error: Some(error),
        grok: None,
    }))
}

/// One request that any Grok account of this connection can answer.
struct Opening<'l, 'g, 'a> {
    http: &'l Http,
    direct: &'l GrokHttp,
    wire: &'l Wire,
    cancel: &'l Cancel,
    attempt: tokio::sync::Mutex<&'g mut SendGuard<'a>>,
}

impl Ask for Opening<'_, '_, '_> {
    type Answer = Response;

    fn ask<'a>(&'a self, slot: &'a Arc<Slot>) -> BoxFuture<'a, Result<Self::Answer, Halt>> {
        Box::pin(async {
            let session = self.direct.session(slot)?;
            let mut attempt = self.attempt.lock().await;
            // Another account's error says nothing about this one.
            attempt.usage.failure = None;
            let mut stale: Option<String> = None;
            loop {
                let secret = session
                    .bearer(stale.as_deref(), self.cancel)
                    .await
                    .inspect_err(|halt| {
                        if *halt == Halt::SignedOut {
                            slot.report(Report::AuthError);
                        }
                    })?;
                let body = effort_body(self.wire)?;
                let request = self
                    .http
                    .client
                    .post(&self.http.url)
                    .bearer_auth(&secret)
                    .header("content-type", "application/json")
                    .header("accept", "text/event-stream")
                    .body(body);
                attempt.retry_reason = None;
                let error = match attempt.dispatch(self.cancel, request).await {
                    Ok(response) => return Ok(response),
                    Err(error) => error,
                };
                match attempt.trouble.take() {
                    // xAI refused the bearer before reading the request.
                    // Renew it once and send the same request again.
                    Some(Trouble::SignIn) if stale.is_none() => stale = Some(secret),
                    Some(trouble) => return Err(trouble.stop(slot)),
                    None => return Err(error.into()),
                }
            }
        })
    }
}

/// The client for model requests to this address.
pub(super) fn http(url: &reqwest::Url) -> Result<Client, ModelError> {
    http_client(url)
        .and_then(|client| {
            client
                .dns_resolver(Arc::new(Resolver(lookup)))
                .connect_timeout(Duration::from_secs(30))
                .read_timeout(SILENCE)
                .timeout(MAX_ATTEMPT)
                .pool_max_idle_per_host(8)
                .build()
                .ok()
        })
        .ok_or_else(|| ModelError::Fatal("Invalid model configuration".into()))
}

/// A bounded error body, or null if it is not JSON.
pub(super) async fn failed_body(
    cancel: &Cancel,
    response: &mut Response,
    reason: &mut Option<&'static str>,
) -> Result<Value, ModelError> {
    let mut bytes = Vec::new();
    while let Some(chunk) = interruptible(cancel, response.chunk(), reason).await? {
        if bytes.len() + chunk.len() > 65536 {
            break;
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

pub(super) async fn interruptible<T>(
    cancel: &Cancel,
    op: impl Future<Output = reqwest::Result<T>>,
    reason: &mut Option<&'static str>,
) -> Result<T, ModelError> {
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(ModelError::Cancelled),
        result = tokio::time::timeout(SILENCE, op) => match result {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(error)) => Err(transport_error(error, reason)),
            Err(_) => { *reason = Some(CONNECTION); Err(later()) }
        },
    }
}

fn transport_error(error: reqwest::Error, reason: &mut Option<&'static str>) -> ModelError {
    use std::error::Error;
    if error.is_builder() {
        return ModelError::Fatal("Invalid model configuration".into());
    }
    let mut cause = error.source();
    while let Some(source) = cause {
        if source.is::<LookupFailed>() {
            *reason = Some(LOOKUP);
            return later();
        }
        if matches!(
            source.downcast_ref::<rustls::Error>(),
            Some(rustls::Error::InvalidCertificate(_) | rustls::Error::NoCertificatesPresented)
        ) {
            return ModelError::Fatal("Model certificate was not accepted".into());
        }
        // io::Error::source skips the inner error itself.
        cause = match source
            .downcast_ref::<std::io::Error>()
            .and_then(|e| e.get_ref())
        {
            Some(inner) => Some(inner),
            None => source.source(),
        };
    }
    *reason = Some(CONNECTION);
    later()
}

impl SendGuard<'_> {
    fn premature_end(&mut self) -> ModelError {
        if self.served.is_some() {
            self.retry_reason = Some("ChatGPT stream ended before a terminal event.");
        }
        later()
    }

    async fn dispatch(
        &mut self,
        cancel: &Cancel,
        request: reqwest::RequestBuilder,
    ) -> Result<Response, ModelError> {
        self.usage.failure = None;
        let sent = interruptible(cancel, request.send(), &mut self.retry_reason).await;
        let rest = self.billing.as_ref().and_then(|b| b.route.rest.clone());
        let mut response = match sent {
            Ok(response) => response,
            Err(error) => {
                if let Some(rest) = rest.filter(|_| error != ModelError::Cancelled) {
                    rest.after(None, None);
                }
                return Err(error);
            }
        };
        if response.status().is_success() {
            return Ok(response);
        }
        let status = response.status().as_u16();
        let retry = response.headers().get(RETRY_AFTER).cloned();
        let retry = retry.as_ref().and_then(|s| s.to_str().ok());
        // Even if the body breaks off, the status already arrived.
        self.usage.failure = Some(http_failure(status, &Value::Null, retry));
        let body = failed_body(cancel, &mut response, &mut self.retry_reason).await?;
        let failure = http_failure(status, &body, retry);
        self.usage.failure = Some(failure);
        if let Some(rest) = rest {
            crate::coralbricks::pause(&rest, status, &body);
        }
        let error = self.provider_error(status, &body, retry);
        // Waiting hours for an allowance is the person's choice, not a retry.
        let stencil = self.billing.as_ref().is_some_and(|b| b.route.stencil);
        let wait = failure.retry_after_ms.filter(|_| stencil && status == 429);
        let limit = wait.and_then(|wait| limited(wait, self.recorder.clock.now()));
        Err(limit.unwrap_or(error))
    }

    fn provider_error(&mut self, status: u16, body: &Value, retry: Option<&str>) -> ModelError {
        if self.billing.is_some() {
            if let Err(error) = self.observe_chat(body) {
                return error;
            }
        } else {
            let response = body.get("response").unwrap_or(body);
            let mut counts = psys_outlets::usage::Observations::new(self.format);
            if self.format == Format::Responses {
                self.prompt = response["error"]["usage"]["input_tokens"]
                    .as_u64()
                    .or_else(|| response["usage"]["input_tokens"].as_u64());
            }
            counts.observe(&response["usage"]);
            counts.observe(&response["error"]["usage"]);
            let update = counts.usage(
                response["model"].as_str().map(String::from),
                response["account"].as_str().map(String::from),
            );
            psys_outlets::usage::merge(&mut self.usage, update);
        }
        // Only an answer in progress arrives here, so its limit is not retried
        // within the attempt. A new attempt starts on the next sign-in.
        let served = self.served.as_ref();
        let limit = served.and_then(|serving| serving.stopped(body, &self.model));
        let error = if let Some(limit) = limit {
            limit
        } else if self.billing.as_ref().is_some_and(|b| b.route.grok) {
            let (error, trouble) = grok::classify(status, body, retry);
            self.trouble = trouble;
            error
        } else {
            classify(status, body, retry)
        };
        self.rejected = self.first_piece.is_none()
            && matches!(error, ModelError::TooLong | ModelError::Refused(_));
        if matches!(error, ModelError::Later { .. }) {
            self.retry_reason = Some(GATEWAY);
        }
        error
    }
}

enum Decoder {
    Chat(Chat),
    Messages(Box<Anthropic>),
    Responses(Box<Responses>),
}

fn json_response(response: &Response) -> bool {
    response.status() == reqwest::StatusCode::OK
        && response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"))
}

enum Incoming {
    Events(Frames),
    Json(Vec<u8>),
}

impl Incoming {
    fn of(decoder: &Decoder, response: Option<&Response>) -> Self {
        if matches!(decoder, Decoder::Responses(_)) && response.is_some_and(json_response) {
            Self::Json(Vec::new())
        } else {
            Self::Events(Frames::default())
        }
    }
}

struct Answer<'a> {
    deadline: tokio::time::Instant,
    attempt: Option<SendGuard<'a>>,
    response: Option<Response>,
    cancel: &'a Cancel,
    decoder: Decoder,
    incoming: Incoming,
    pieces: VecDeque<Piece>,
    pending_error: Option<ModelError>,
    grok: Option<&'a GrokHttp>,
}

impl Answer<'_> {
    fn decode(&mut self, raw: &str) -> Result<(), ModelError> {
        let attempt = self.attempt.as_mut().ok_or_else(later)?;
        if raw == "[DONE]" {
            if attempt.served.is_some() {
                return Err(attempt.premature_end());
            }
            let Decoder::Chat(chat) = &mut self.decoder else {
                return Err(malformed());
            };
            self.pieces = chat.finish(attempt)?.into();
            return Ok(());
        }
        let direct = matches!(self.incoming, Incoming::Json(_));
        if !matches!(self.decoder, Decoder::Chat(_)) {
            let failed = if direct {
                #[derive(serde::Deserialize)]
                struct Body<'a> {
                    #[serde(borrow)]
                    error: Option<&'a serde_json::value::RawValue>,
                }
                serde_json::from_str::<Body>(raw).is_ok_and(|body| body.error.is_some())
            } else {
                #[derive(serde::Deserialize)]
                struct Event<'a> {
                    #[serde(borrow)]
                    r#type: std::borrow::Cow<'a, str>,
                }
                match serde_json::from_str::<Event>(raw) {
                    Ok(event) => matches!(event.r#type.as_ref(), "error" | "response.failed"),
                    // Let Responses report its own structural diagnostic.
                    Err(_) if matches!(self.decoder, Decoder::Responses(_)) => false,
                    Err(_) => return Err(malformed()),
                }
            };
            if failed {
                let failure: Value = serde_json::from_str(raw).map_err(|_| malformed())?;
                self.pending_error = Some(attempt.provider_error(200, &failure, None));
                if attempt.usage != psys_types::Usage::default() {
                    self.pieces.push_back(Piece::Usage(attempt.usage.clone()));
                }
                return Ok(());
            }
        }
        match &mut self.decoder {
            Decoder::Chat(chat) => {
                let event: Value = serde_json::from_str(raw).map_err(|_| malformed())?;
                let previous = attempt.usage.clone();
                let result = if !event["error"].is_null() {
                    let error = attempt.provider_error(200, &event, None);
                    match (attempt.trouble.take(), self.grok) {
                        (Some(trouble), Some(direct)) => {
                            let account = attempt.usage.account.as_deref().unwrap_or_default();
                            Err(direct.interrupted(account, trouble, &attempt.model))
                        }
                        // The answer is whole. An error after it, such as one
                        // from the gateway's own bookkeeping, takes nothing back.
                        _ if chat.answered() => chat.finish(attempt),
                        // The request was accepted and an answer was on its way,
                        // so whatever broke it off may not happen again.
                        _ if error == unexplained(200) && chat.began() => {
                            attempt.retry_reason = Some(GATEWAY);
                            Err(later())
                        }
                        _ => Err(error),
                    }
                } else {
                    attempt
                        .observe_chat(&event)
                        .and_then(|()| chat.event(&event))
                };
                if attempt.usage != previous {
                    self.pieces.push_back(Piece::Usage(attempt.usage.clone()));
                }
                match result {
                    Ok(pieces) => self.pieces.extend(pieces),
                    Err(error) => self.pending_error = Some(error),
                }
            }
            Decoder::Messages(d) => {
                self.pieces = d.event(raw)?.into();
                attempt.thought.tokens = d.thinking_tokens;
            }
            Decoder::Responses(d) => {
                let result = if direct { d.body(raw) } else { d.event(raw) };
                attempt.prompt = d.prompt;
                attempt.thought.tokens = d.thinking_tokens;
                if let Some(reason) = d.retry_reason {
                    // Later carries only the delay. The live host may discard measurements.
                    use std::io::Write;
                    attempt.retry_reason = Some(reason);
                    let _ = writeln!(std::io::stderr(), "{reason}");
                }
                match result {
                    Ok(pieces) => self.pieces = pieces.into(),
                    Err(error) if d.usage != psys_types::Usage::default() => {
                        self.pieces
                            .push_back(Piece::Usage(std::mem::take(&mut d.usage)));
                        self.pending_error = Some(error);
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        Ok(())
    }

    async fn receive(&mut self) -> Result<Option<String>, ModelError> {
        if let Incoming::Events(frames) = &mut self.incoming
            && let Some(raw) = frames.ready.pop_front()
        {
            return Ok(Some(raw));
        }
        let response = self.response.as_mut().ok_or_else(later)?;
        let attempt = self.attempt.as_mut().ok_or_else(later)?;
        let chunk = interruptible(self.cancel, response.chunk(), &mut attempt.retry_reason).await?;
        match (&mut self.incoming, chunk) {
            (Incoming::Events(frames), Some(chunk)) => frames.feed(&chunk)?,
            (Incoming::Events(_), None) => return Err(attempt.premature_end()),
            (Incoming::Json(bytes), Some(chunk)) => {
                if chunk.len() > MAX_EVENT - bytes.len() {
                    return Err(later());
                }
                bytes.extend_from_slice(&chunk);
            }
            (Incoming::Json(bytes), None) => {
                // Only EOF rules out trailing data after a complete call.
                self.response = None;
                let raw = String::from_utf8(std::mem::take(bytes)).map_err(|_| malformed())?;
                return Ok(Some(raw));
            }
        }
        Ok(None)
    }

    async fn read(&mut self) -> Result<Piece, ModelError> {
        loop {
            if self.cancel.is_cancelled() {
                return Err(ModelError::Cancelled);
            }
            if let Some(piece) = self.pieces.pop_front() {
                return Ok(piece);
            }
            // Usage and its pending error came from the same decoded response.
            // A deadline between reads must not turn a refusal into a retry.
            if let Some(error) = self.pending_error.take() {
                return Err(error);
            }
            // HTTP timeouts cover pending reads. Check buffered events too,
            // after draining any pieces from an already validated terminal event.
            if tokio::time::Instant::now() >= self.deadline {
                return Err(later());
            }
            let Some(raw) = self.receive().await? else {
                continue;
            };
            self.decode(&raw)?;
            if let Some(attempt) = &mut self.attempt {
                for piece in &self.pieces {
                    match piece {
                        Piece::Text(_) | Piece::Block(_) => attempt.received(),
                        Piece::Usage(usage) => attempt.usage = usage.clone(),
                        Piece::End(_) => {}
                    }
                }
            }
        }
    }
}

impl Answering for Answer<'_> {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async {
            self.attempt.as_ref()?;
            let result = self.read().await;
            if let Some(attempt) = &mut self.attempt {
                match result {
                    Ok(Piece::End(psys_types::Stop::Done | psys_types::Stop::Calls)) => {
                        attempt.completion = Completion::Completed
                    }
                    Ok(Piece::End(psys_types::Stop::Refused)) => {
                        attempt.rejected = attempt.first_piece.is_none();
                        attempt.completion = Completion::Failed;
                    }
                    Err(ModelError::Cancelled) => attempt.rejected = false,
                    Err(_) | Ok(Piece::End(psys_types::Stop::CutOff)) => {
                        attempt.completion = Completion::Failed
                    }
                    _ => {}
                }
            }
            if matches!(
                result,
                Err(ModelError::Later { .. } | ModelError::MalformedStream(_))
                    | Ok(Piece::End(psys_types::Stop::CutOff))
            ) && let Some(attempt) = &mut self.attempt
            {
                let detail = result.as_ref().err().and_then(responses_diagnostic);
                attempt.retry_reason.get_or_insert(detail.unwrap_or(ANSWER));
            }
            if matches!(result, Err(_) | Ok(Piece::End(_))) {
                self.response = None;
                self.attempt = None
            }
            Some(result)
        })
    }
}
