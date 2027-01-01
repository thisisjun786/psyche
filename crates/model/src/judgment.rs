// SPDX-License-Identifier: AGPL-3.0-only
//! Dedicated, product-selected judgment gateway. Each send makes one bounded
//! HTTP attempt. Share a gateway across sessions to retain outage history.
mod answers;
mod channel;
mod failover;
mod wire;

pub(crate) use answers::Answers;
pub use channel::ModelJudge;
pub use failover::FailoverJudge;
pub use wire::DecisionProtocol;
pub(crate) use wire::same_model;

use crate::{
    lanes::{Attempt, address, key_header, refused_unbilled, same_record, secret},
    live::{Clock, http_client},
    stencil,
};
use psys_outlets::{
    At, BoxFuture, Cancel, Owner,
    budget::{Allowance, Task},
    capability::{
        Capability, InvalidRoute, Lane, Output, Record, RouteKey, RouteKind, Subject, Trial,
        Trouble, public_name,
    },
    judgment::*,
    receipt::{Outcome, Receipts},
};
use reqwest::{
    Client, Url,
    header::{AUTHORIZATION, CONTENT_TYPE, HeaderValue},
};
use std::{
    env,
    io::Write,
    num::NonZeroUsize,
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering::Relaxed},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::time::Instant;

const INVALID: &str = "Invalid judgment gateway configuration";
const MAX_BATCH: usize = 128;
/// Hosted judges often take longer than half a second for one batch.
const WAIT: Duration = Duration::from_millis(1200);
/// Nobody waits a minute for advice.
const LONGEST_WAIT: u64 = 60_000;
const TRIAL_WAIT: Duration = Duration::from_secs(30);
const OUTAGE: u8 = 3;
const PICTURES: [&str; 3] = ["png", "jpeg", "jpg"];

/// What receipts call the two connections of a dedicated judge.
const PASS: &str = "omp-pass";
const DEDICATED: &str = "judgment";

#[derive(Clone)]
pub struct JudgmentGateway {
    client: Client,
    endpoint: Url,
    protocol: DecisionProtocol,
    /// The key itself and the header that carries it.
    key: Option<(String, HeaderValue)>,
    model: String,
    cap: NonZeroUsize,
    vision: bool,
    wait: Duration,
    /// The picture formats that this model reads.
    pictures: &'static [&'static str],
    /// Whether Stencil Cloud serves this route.
    stencil: bool,
    budget: Option<Arc<dyn Allowance>>,
    record: Option<Arc<Record>>,
    ledger: Option<Ledger>,
    failures: Arc<AtomicU8>,
}

/// What one attempt showed about the route.
#[derive(Default)]
struct Seen {
    sent: bool,
    /// The provider certainly did no work.
    free: bool,
    late: bool,
    status: Option<u16>,
    wait: Option<Duration>,
    /// What the service says about the bill, if anything.
    billed: Option<bool>,
}

/// For a send that nobody asked to report.
struct Untimed;
impl Clock for Untimed {
    fn now(&self) -> At {
        At(0)
    }
}

#[derive(Clone)]
struct Ledger {
    account: String,
    clock: Arc<dyn Clock>,
    receipts: Receipts,
}

fn now() -> Duration {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
}

impl JudgmentGateway {
    /// Configure a dedicated endpoint by its full address. Only loopback may
    /// use plain HTTP. The key can also be a `RIYA_FILE:` or `RIYA_KEYCHAIN:`
    /// reference, which is read here once.
    ///
    /// # Errors
    /// Fails if a setting is invalid or the key cannot be read.
    pub fn new(
        endpoint: &str,
        protocol: DecisionProtocol,
        model: &str,
        api_key: Option<&str>,
        batch_cap: NonZeroUsize,
        supports_box: bool,
    ) -> Result<Self, &'static str> {
        let endpoint = address(endpoint).ok_or(INVALID)?;
        if !public_name(model)
            || batch_cap.get() > MAX_BATCH
            || (supports_box && protocol == DecisionProtocol::OpenAi)
        {
            return Err(INVALID);
        }
        let key = api_key
            .map(|key| {
                let key = secret(key).map_err(|_| INVALID)?;
                let header = key_header("Bearer ", &key).ok_or(INVALID)?;
                Ok::<_, &'static str>((key, header))
            })
            .transpose()?;
        Ok(Self {
            client: http_client(&endpoint)
                .ok_or(INVALID)?
                .build()
                .map_err(|_| INVALID)?,
            endpoint,
            protocol,
            key,
            model: model.into(),
            cap: batch_cap,
            vision: supports_box,
            wait: WAIT,
            pictures: &PICTURES,
            stencil: false,
            budget: None,
            record: None,
            ledger: None,
            failures: Arc::default(),
        })
    }

    /// How long one send may take. The question's own deadline still applies.
    #[must_use]
    pub const fn waiting(mut self, wait: Duration) -> Self {
        self.wait = wait;
        self
    }

    /// Send only what this record verifies for this exact route. Anything else
    /// is unsupported and stays here.
    #[must_use]
    pub fn verified(mut self, record: Arc<Record>) -> Self {
        self.record = Some(record);
        self
    }

    /// Report every send. `account` is a public label for the key.
    #[must_use]
    pub fn reporting(mut self, account: String, clock: Arc<dyn Clock>, receipts: Receipts) -> Self {
        self.ledger = Some(Ledger {
            account,
            clock,
            receipts,
        });
        self
    }

    /// Admit every send to this budget before it leaves. The runner's budget
    /// admits a batch once, so use this for the judge behind a
    /// [`FailoverJudge`] and leave the runner's unset.
    #[must_use]
    pub fn metered(mut self, budget: Arc<dyn Allowance>) -> Self {
        budget.reserve_judgments();
        self.budget = Some(budget);
        self
    }

    /// The key itself, for a host that has to mask it in everything it shows
    /// or stores. The setting may only hold a reference to it.
    #[must_use]
    pub fn hidden(&self) -> Option<&str> {
        self.key.as_ref().map(|(key, _)| key.as_str())
    }

    /// Describe this route for a registration.
    ///
    /// # Errors
    /// Fails if the route cannot be stored without revealing something.
    pub fn route_key(&self) -> Result<RouteKey, InvalidRoute> {
        let route = RouteKey {
            lane: Lane::Decision,
            route_kind: RouteKind::Api,
            api_protocol: self.protocol.name().into(),
            provider_or_endpoint: RouteKey::endpoint(self.endpoint.as_str())?,
            client_version: None,
            model_id: self.model.clone(),
        };
        route.check()?;
        Ok(route)
    }

    /// Serve this route from Stencil Cloud. It wants to know its client and
    /// refuses the header that other hosts need for a picture.
    fn on_stencil(mut self, pictures: &'static [&'static str]) -> Self {
        self.stencil = true;
        self.pictures = pictures;
        self
    }

    fn permits(&self, questions: &[JudgmentQuestion]) -> bool {
        let Some(record) = &self.record else {
            return true;
        };
        let options: Vec<_> = questions
            .iter()
            .map(|question| Capability::of(&question.primitive))
            .collect();
        self.route_key()
            .is_ok_and(|here| same_record(record, &here))
            && record.allow(&options).is_ok()
    }

    /// No judgment settings means no provider. A partial route is an error.
    pub fn from_env() -> Result<Option<Self>, &'static str> {
        Self::from_settings(|name| env::var_os(name))
    }

    fn from_settings(
        read: impl Fn(&str) -> Option<std::ffi::OsString>,
    ) -> Result<Option<Self>, &'static str> {
        let setting = |name| {
            read(name)
                .map(|s| s.into_string().map_err(|_| INVALID))
                .transpose()
        };
        let url = setting("PSYCHE_JUDGMENT_URL")?;
        let model = setting("PSYCHE_JUDGMENT_MODEL")?;
        let key = setting("PSYCHE_JUDGMENT_API_KEY")?;
        let cap = setting("PSYCHE_JUDGMENT_BATCH_CAP")?;
        let vision = setting("PSYCHE_JUDGMENT_BOX")?;
        let protocol = setting("PSYCHE_JUDGMENT_PROTOCOL")?;
        let wait = setting("PSYCHE_JUDGMENT_WAIT_MS")?;
        if [&url, &model, &key, &cap, &vision, &protocol, &wait]
            .iter()
            .all(|setting| setting.is_none())
        {
            return Ok(None);
        }
        let wait = match wait {
            Some(wait) => wait
                .parse()
                .ok()
                .filter(|ms| (1..=LONGEST_WAIT).contains(ms))
                .map(Duration::from_millis)
                .ok_or(INVALID)?,
            None => WAIT,
        };
        Self::new(
            &url.ok_or(INVALID)?,
            match protocol {
                Some(name) => DecisionProtocol::from_name(&name).ok_or(INVALID)?,
                None => DecisionProtocol::default(),
            },
            &model.ok_or(INVALID)?,
            key.as_deref(),
            cap.as_deref()
                .unwrap_or("16")
                .parse()
                .map_err(|_| INVALID)?,
            vision
                .as_deref()
                .unwrap_or("false")
                .parse()
                .map_err(|_| INVALID)?,
        )
        .map(|gateway| Some(gateway.waiting(wait)))
    }

    async fn post(
        &self,
        encoded: wire::Encoded,
        questions: &[JudgmentQuestion],
        attempt: &mut Option<Attempt>,
        seen: &mut Seen,
    ) -> Option<JudgmentResponse> {
        let mut request = self
            .client
            .post(self.endpoint.clone())
            .header(CONTENT_TYPE, "application/json");
        if let Some((_, header)) = &self.key {
            request = request.header(AUTHORIZATION, header.clone());
        }
        if self.stencil {
            request = request.headers(stencil::headers("application/json"));
        } else if encoded.picture {
            request = request.header("TypeSafe-Danger-Zone-Images", "true");
        }
        let failed = |attempt: &mut Option<Attempt>, outcome| {
            if let Some(attempt) = attempt {
                attempt.receipt.outcome = outcome;
            }
        };
        failed(attempt, Outcome::Unknown);
        seen.sent = true;
        let mut response = match request.body(encoded.body).send().await {
            Ok(response) => response,
            Err(error) => {
                seen.free = error.is_connect() || error.is_builder();
                if let Some(attempt) = attempt.as_mut().filter(|_| seen.free) {
                    attempt.unsent();
                }
                return None;
            }
        };
        failed(attempt, Outcome::Failed);
        let status = response.status().as_u16();
        seen.status = Some(status);
        seen.wait = stencil::wait(response.headers());
        seen.free = refused_unbilled(status);
        if let Some(attempt) = attempt.as_mut().filter(|_| seen.free) {
            attempt.rejected();
        }
        if self.stencil {
            seen.billed = stencil::billed(response.headers());
            if let Some(attempt) = attempt.as_mut().filter(|_| seen.billed == Some(false)) {
                attempt.exempt();
            }
        }
        if let Some(attempt) = attempt {
            let id = response.headers().get("x-request-id");
            let id = id.and_then(|id| id.to_str().ok());
            attempt.receipt.provider_request_id = id.filter(|id| id.len() <= 200).map(Into::into);
        }
        if response
            .content_length()
            .is_some_and(|n| n > wire::MAX_BYTES as u64)
        {
            return None;
        }
        let mut body = wire::Body::new(wire::MAX_BYTES);
        while let Some(chunk) = response.chunk().await.ok()? {
            body.write_all(&chunk).ok()?;
        }
        if self.stencil {
            seen.status = Some(stencil::meaning(status, &body.bytes));
        }
        let decoded = wire::decode(
            self.protocol,
            &body.bytes,
            response.status().is_success(),
            &self.model,
            questions,
        )?;
        if let Some(attempt) = attempt {
            let receipt = &mut attempt.receipt;
            receipt.resolved_model = decoded.model.filter(|name| public_name(name));
            receipt.cost_usd = decoded.cost_usd;
            if let Some(usage) = &decoded.response.usage {
                receipt.input_tokens = usage.tokens.input;
                receipt.cache_read = usage.tokens.cache_read;
                receipt.cache_write = usage.tokens.cache_write;
                receipt.output_tokens = usage.tokens.output;
            }
            if let Ok(answers) = &decoded.response.answers {
                let refused = answers.iter().all(|(_, a)| *a == Judgment::Refused);
                receipt.outcome = if refused {
                    Outcome::Refused
                } else {
                    Outcome::Completed
                };
            }
        }
        let mut response = decoded.response;
        if let Some(usage) = &mut response.usage {
            usage.tokens.route = Some(JudgmentProvider::route(self).into());
        }
        Some(response)
    }

    async fn attempt(&self, questions: &[JudgmentQuestion], cancel: &Cancel) -> JudgmentResponse {
        self.observed(questions, cancel, &mut Seen::default()).await
    }

    async fn observed(
        &self,
        questions: &[JudgmentQuestion],
        cancel: &Cancel,
        seen: &mut Seen,
    ) -> JudgmentResponse {
        let failed = |error| JudgmentResponse {
            answers: Err(error),
            usage: None,
        };
        let transient = || failed(ProviderError::Transient);
        if cancel.is_cancelled()
            || questions.is_empty()
            || questions.len() > self.cap.get()
            || questions[0].scope.model_path != self.model
        {
            return transient();
        }
        let boxes = questions
            .iter()
            .any(|q| matches!(q.primitive, Primitive::Box { .. }));
        if boxes && !self.vision || !self.permits(questions) {
            return failed(ProviderError::Unsupported);
        }
        let deadline = Duration::from_millis(questions[0].scope.deadline.0);
        let remaining = deadline.saturating_sub(now());
        let until = Instant::now() + self.wait.min(remaining);
        if until <= Instant::now() {
            return transient();
        }
        let encoded = match wire::encode(self.protocol, &self.model, questions, self.pictures) {
            Ok(encoded) => encoded,
            Err(wire::Unsent::Invalid) => return transient(),
            Err(wire::Unsent::Unsupported) => return failed(ProviderError::Unsupported),
        };
        if cancel.is_cancelled() || until <= Instant::now() {
            return transient();
        }
        // A dropped third attempt could not report an outage to its caller.
        if self
            .failures
            .compare_exchange(OUTAGE, OUTAGE - 1, Relaxed, Relaxed)
            .is_ok()
        {
            return failed(ProviderError::GatewayOutage);
        }
        let permit = match self.budget.clone().map(|b| b.admit(Task::Judgment)) {
            Some(Err(stop)) => return failed(ProviderError::BudgetDeferred(stop)),
            Some(Ok(permit)) => Some(permit),
            None => None,
        };
        let mut guard = InFlight {
            failures: &self.failures,
            cancel,
            finished: remaining < self.wait,
        };
        let ledger = self.ledger.clone().or_else(|| {
            permit.as_ref().map(|_| Ledger {
                account: String::new(),
                clock: Arc::new(Untimed),
                receipts: Arc::new(|_| {}),
            })
        });
        let mut attempt = ledger.map(|ledger| {
            Attempt::new(
                Lane::Decision,
                self.model.clone(),
                ledger.account,
                ledger.clock,
                ledger.receipts,
            )
            .admitted(permit)
            .prepaid(self.stencil)
        });
        let mut response = tokio::select! {
            biased;
            result = self.post(encoded, questions, &mut attempt, seen) => result.unwrap_or_else(transient),
            _ = cancel.cancelled() => {
                if let Some(attempt) = &mut attempt {
                    attempt.receipt.outcome = Outcome::Cancelled;
                }
                return transient();
            }
            _ = tokio::time::sleep_until(until) => {
                seen.late = true;
                // The caller left too little time to judge the gateway's health.
                if remaining < self.wait {
                    return transient();
                }
                transient()
            }
        };
        guard.finished = true;
        if cancel.is_cancelled() {
            response.answers = Err(ProviderError::Transient);
            return response;
        }
        if Instant::now() >= until {
            response.answers = Err(ProviderError::Transient);
            if remaining < self.wait {
                return response;
            }
        }
        if response.answers.is_ok() {
            self.failures.store(0, Relaxed);
        } else if guard.record_failure(OUTAGE - 1) >= OUTAGE - 1 {
            response.answers = Err(ProviderError::GatewayOutage);
        }
        response
    }
}

struct InFlight<'a> {
    failures: &'a AtomicU8,
    cancel: &'a Cancel,
    /// Skip counting a dropped send, once finished or if its time was short.
    finished: bool,
}

impl InFlight<'_> {
    fn record_failure(&self, cap: u8) -> u8 {
        self.failures.update(Relaxed, Relaxed, |n| (n + 1).min(cap))
    }
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        if !self.finished && !self.cancel.is_cancelled() {
            self.record_failure(OUTAGE);
        }
    }
}

impl JudgmentProvider for JudgmentGateway {
    fn model_path(&self) -> &str {
        &self.model
    }

    fn route(&self) -> &str {
        if self.stencil { PASS } else { DEDICATED }
    }

    fn batch_cap(&self) -> NonZeroUsize {
        self.cap
    }

    fn supports_box(&self) -> bool {
        self.vision
    }

    fn time_limit_ms(&self) -> u64 {
        // End a send here first, so that it counts as a failure.
        u64::try_from(self.wait.as_millis())
            .unwrap_or(u64::MAX)
            .saturating_add(100)
    }

    fn send<'a>(
        &'a self,
        questions: &'a [JudgmentQuestion],
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, JudgmentResponse> {
        Box::pin(self.attempt(questions, cancel))
    }
}

impl Subject for JudgmentGateway {
    fn ask<'a>(
        &'a self,
        trial: &'a Trial,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Output, Trouble>> {
        Box::pin(async move {
            let Trial::Decision { prompt, primitive } = trial else {
                return Err(Trouble::Refused);
            };
            let owner = Owner::new("probe", "probe", "probe").ok_or(Trouble::Refused)?;
            // A trial says nothing about the health of ordinary sends.
            let subject = Self {
                record: None,
                failures: Arc::default(),
                wait: self.wait.max(TRIAL_WAIT),
                ..self.clone()
            };
            let question = JudgmentQuestion {
                id: 0,
                scope: JudgmentScope {
                    owner,
                    visibility_scope: "probe".into(),
                    reference_timestamp: At(0),
                    source_revision: 0,
                    model_path: self.model.clone(),
                    deadline: At(u64::MAX),
                },
                prompt: prompt.clone(),
                primitive: primitive.clone(),
                min_confidence: 0.0,
                depends_on: None,
            };
            let response = subject.attempt(&[question], cancel).await;
            match response.answers {
                Ok(mut answers) => match answers.pop() {
                    Some((_, Judgment::Refused)) | None => Err(Trouble::Inconclusive),
                    Some((_, judgment)) => Ok(Output::Decision(judgment)),
                },
                Err(ProviderError::Unsupported) => Err(Trouble::Refused),
                Err(_) if cancel.is_cancelled() => Err(Trouble::Cancelled),
                Err(_) => Err(Trouble::Inconclusive),
            }
        })
    }
}

#[cfg(test)]
#[test]
fn settings_are_opt_in_and_independent_of_the_writer() {
    let settings = |vars: &[(&str, &str)]| {
        JudgmentGateway::from_settings(|key| {
            vars.iter().find(|(k, _)| *k == key).map(|(_, v)| v.into())
        })
    };
    assert!(
        settings(&[("ICARUS_BASE_URL", "https://writer.invalid")])
            .unwrap()
            .is_none()
    );
    let url = ("PSYCHE_JUDGMENT_URL", "http://localhost:1234/v1/decisions");
    let model = ("PSYCHE_JUDGMENT_MODEL", "pplx-decider-flash-v1.3");
    assert!(settings(&[model]).is_err());
    assert!(settings(&[url]).is_err());
    let route = settings(&[url, model]).unwrap().unwrap();
    assert_eq!(route.model_path(), "pplx-decider-flash-v1.3");
    assert_eq!(route.batch_cap().get(), 16);
    assert!(!route.supports_box());
    let route = settings(&[
        url,
        model,
        ("PSYCHE_JUDGMENT_BATCH_CAP", "2"),
        ("PSYCHE_JUDGMENT_BOX", "true"),
    ])
    .unwrap()
    .unwrap();
    assert_eq!(route.batch_cap().get(), 2);
    assert!(route.supports_box());
    for bad in [
        ("PSYCHE_JUDGMENT_BATCH_CAP", "0"),
        ("PSYCHE_JUDGMENT_BATCH_CAP", "129"),
        ("PSYCHE_JUDGMENT_BOX", "maybe"),
        ("PSYCHE_JUDGMENT_API_KEY", ""),
        ("PSYCHE_JUDGMENT_PROTOCOL", "prose"),
        ("PSYCHE_JUDGMENT_WAIT_MS", "0"),
        ("PSYCHE_JUDGMENT_WAIT_MS", "60001"),
    ] {
        assert!(settings(&[url, model, bad]).is_err());
    }
    let route = settings(&[
        url,
        model,
        ("PSYCHE_JUDGMENT_PROTOCOL", "openai-decisions"),
        ("PSYCHE_JUDGMENT_WAIT_MS", "3000"),
    ])
    .unwrap()
    .unwrap();
    assert_eq!(route.protocol, DecisionProtocol::OpenAi);
    assert_eq!(route.time_limit_ms(), 3100);
    // That protocol has no boxes, so promising them is a mistake.
    let boxes = [
        url,
        model,
        ("PSYCHE_JUDGMENT_PROTOCOL", "openai-decisions"),
        ("PSYCHE_JUDGMENT_BOX", "true"),
    ];
    assert!(settings(&boxes).is_err());
}
