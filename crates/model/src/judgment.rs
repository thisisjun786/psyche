// SPDX-License-Identifier: MIT
//! Dedicated, product-selected judgment gateway. Each send makes one bounded
//! HTTP attempt. Share a gateway across sessions to retain outage history.
mod channel;
mod wire;

pub use channel::ModelJudge;

use crate::live::{http_client, loopback};
use psyche_outlets::{BoxFuture, Cancel, judgment::*};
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
const MAX_WAIT: Duration = Duration::from_millis(400);
const OUTAGE: u8 = 3;

#[derive(Clone)]
pub struct JudgmentGateway {
    client: Client,
    endpoint: Url,
    key: Option<HeaderValue>,
    model: String,
    cap: NonZeroUsize,
    vision: bool,
    failures: Arc<AtomicU8>,
}

impl JudgmentGateway {
    /// Configure a dedicated JSON endpoint. Only loopback may use plain HTTP.
    pub fn new(
        endpoint: &str,
        model: &str,
        api_key: Option<&str>,
        batch_cap: NonZeroUsize,
        supports_box: bool,
    ) -> Result<Self, &'static str> {
        let endpoint = Url::parse(endpoint).map_err(|_| INVALID)?;
        if !(endpoint.scheme() == "https" || endpoint.scheme() == "http" && loopback(&endpoint))
            || endpoint.query().is_some()
            || endpoint.fragment().is_some()
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
            || model.is_empty()
            || model.trim() != model
            || model.contains(char::is_control)
            || batch_cap.get() > MAX_BATCH
        {
            return Err(INVALID);
        }
        let key = api_key
            .map(|s| {
                if s.is_empty()
                    || s.contains(char::is_whitespace)
                    || model.contains(s)
                    || endpoint.as_str().contains(s)
                {
                    return Err(INVALID);
                }
                let mut value =
                    HeaderValue::from_str(&format!("Bearer {s}")).map_err(|_| INVALID)?;
                value.set_sensitive(true);
                Ok(value)
            })
            .transpose()?;
        Ok(Self {
            client: http_client(&endpoint)
                .ok_or(INVALID)?
                .build()
                .map_err(|_| INVALID)?,
            endpoint,
            key,
            model: model.into(),
            cap: batch_cap,
            vision: supports_box,
            failures: Arc::default(),
        })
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
        if url.is_none() && model.is_none() && key.is_none() && cap.is_none() && vision.is_none() {
            return Ok(None);
        }
        Self::new(
            &url.ok_or(INVALID)?,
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
        .map(Some)
    }

    async fn post(
        &self,
        body: Vec<u8>,
        questions: &[JudgmentQuestion],
    ) -> Option<JudgmentResponse> {
        let mut request = self
            .client
            .post(self.endpoint.clone())
            .header(CONTENT_TYPE, "application/json");
        if let Some(key) = &self.key {
            request = request.header(AUTHORIZATION, key.clone());
        }
        let mut response = request.body(body).send().await.ok()?;
        if response
            .content_length()
            .is_some_and(|n| n > wire::MAX_BYTES as u64)
        {
            return None;
        }
        let mut bytes = wire::Body(Vec::new());
        while let Some(chunk) = response.chunk().await.ok()? {
            bytes.write_all(&chunk).ok()?;
        }
        wire::decode(
            &bytes.0,
            response.status().is_success(),
            &self.model,
            questions,
        )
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
            || (!self.vision
                && questions
                    .iter()
                    .any(|q| matches!(q.primitive, Primitive::Box { .. })))
        {
            return transient();
        }
        let deadline = Duration::from_millis(questions[0].scope.deadline.0);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let remaining = deadline.saturating_sub(now);
        let until = Instant::now() + MAX_WAIT.min(remaining);
        if until <= Instant::now() {
            return transient();
        }
        let Some(body) = wire::encode(&self.model, questions) else {
            return transient();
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
        let mut guard = InFlight {
            failures: &self.failures,
            cancel,
            finished: remaining < MAX_WAIT,
        };
        let mut response = tokio::select! {
            biased;
            result = self.post(body, questions) => result.unwrap_or_else(transient),
            _ = cancel.cancelled() => return transient(),
            _ = tokio::time::sleep_until(until) => {
                // The caller left too little time to judge the gateway's health.
                if remaining < MAX_WAIT {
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
            if remaining < MAX_WAIT {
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

    fn send<'a>(
        &'a self,
        questions: &'a [JudgmentQuestion],
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, JudgmentResponse> {
        Box::pin(self.attempt(questions, cancel))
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
    let url = ("PSYCHE_JUDGMENT_URL", "http://localhost:1234/v1/judgments");
    let model = ("PSYCHE_JUDGMENT_MODEL", "Decider-4B");
    assert!(settings(&[model]).is_err());
    assert!(settings(&[url]).is_err());
    let route = settings(&[url, model]).unwrap().unwrap();
    assert_eq!(route.model_path(), "Decider-4B");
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
    ] {
        assert!(settings(&[url, model, bad]).is_err());
    }
}
