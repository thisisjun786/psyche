// SPDX-License-Identifier: AGPL-3.0-only
//! Dedicated, product-selected judgment gateway. Each send makes one bounded
//! HTTP attempt. Share a gateway across sessions to retain outage history.
mod channel;
mod wire;

pub use channel::ModelJudge;
pub use wire::DecisionProtocol;

use crate::{
    lanes::{Attempt, address, key_header, same_record, secret},
    live::{Clock, check_json, http_client},
};
use psyche_outlets::{
    At, BoxFuture, Cancel, Owner,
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
const WAIT: Duration = Duration::from_millis(400);
/// Nobody waits a minute for advice.
const LONGEST_WAIT: u64 = 60_000;
const TRIAL_WAIT: Duration = Duration::from_secs(30);
const OUTAGE: u8 = 3;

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
    record: Option<Arc<Record>>,
    ledger: Option<Ledger>,
    failures: Arc<AtomicU8>,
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
                if model.contains(&key) || endpoint.as_str().contains(&key) {
                    return Err(INVALID);
                }
                let header = key_header("Bearer ", &key).ok_or(INVALID)?;
                Ok((key, header))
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
    ) -> Option<JudgmentResponse> {
        let mut request = self
            .client
            .post(self.endpoint.clone())
            .header(CONTENT_TYPE, "application/json");
        if let Some((_, header)) = &self.key {
            request = request.header(AUTHORIZATION, header.clone());
        }
        if encoded.picture {
            request = request.header("TypeSafe-Danger-Zone-Images", "true");
        }
        let failed = |attempt: &mut Option<Attempt>, outcome| {
            if let Some(attempt) = attempt {
                attempt.receipt.outcome = outcome;
            }
        };
        failed(attempt, Outcome::Unknown);
        let mut response = request.body(encoded.body).send().await.ok()?;
        failed(attempt, Outcome::Failed);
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
        let mut decoded = wire::decode(
            self.protocol,
            &body.bytes,
            response.status().is_success(),
            &self.model,
            questions,
        )?;
        // A provider can repeat the key where its model name belongs.
        if decoded
            .model
            .as_ref()
            .is_some_and(|name| self.reveals(name))
        {
            decoded.model = None;
            if let Some(usage) = &mut decoded.response.usage {
                usage.tokens.model = None;
            }
        }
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
        Some(decoded.response)
    }

    async fn attempt(&self, questions: &[JudgmentQuestion], cancel: &Cancel) -> JudgmentResponse {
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
        let encoded = match wire::encode(self.protocol, &self.model, questions) {
            Ok(encoded) => encoded,
            Err(wire::Unsent::Invalid) => return transient(),
            Err(wire::Unsent::Unsupported) => return failed(ProviderError::Unsupported),
        };
        // Two questions can hold the two halves of it.
        let prompts: String = questions.iter().map(|q| q.prompt.as_str()).collect();
        if let Some((key, _)) = &self.key
            && (check_json(&encoded.body, key).is_err() || prompts.contains(key))
        {
            return transient();
        }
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
        let mut guard = InFlight {
            failures: &self.failures,
            cancel,
            finished: remaining < self.wait,
        };
        let mut attempt = self.ledger.clone().map(|ledger| {
            Attempt::new(
                Lane::Decision,
                self.model.clone(),
                ledger.account,
                {
                    let gateway = self.clone();
                    Arc::new(move |text| gateway.reveals(text))
                },
                ledger.clock,
                ledger.receipts,
            )
        });
        let mut response = tokio::select! {
            biased;
            result = self.post(encoded, questions, &mut attempt) => result.unwrap_or_else(transient),
            _ = cancel.cancelled() => {
                if let Some(attempt) = &mut attempt {
                    attempt.receipt.outcome = Outcome::Cancelled;
                }
                return transient();
            }
            _ = tokio::time::sleep_until(until) => {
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

    fn reveals(&self, text: &str) -> bool {
        self.hidden().is_some_and(|key| text.contains(key))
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
