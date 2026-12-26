// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use super::{Clock, Measurement, Recorder, SendGuard};
use crate::wire;
use psyche_types::{Format, Receipt, Request};
use std::sync::Arc;
use std::{collections::VecDeque, env, time::Duration};

use psyche_outlets::{
    BoxFuture, Cancel,
    model::{Answering, Model, ModelError, Piece, Wire},
};
use reqwest::{
    Client, ClientBuilder, Response,
    header::{HeaderValue, RETRY_AFTER},
};
use serde_json::Value;

use super::{
    anthropic::Anthropic,
    failure::{classify, later, malformed},
    responses::Responses,
    sse::Frames,
};

const SILENCE: Duration = Duration::from_secs(300);
#[cfg(test)]
mod tests;

pub struct Gateway {
    pub(crate) previous: Option<Receipt>,
    recorder: Recorder,
    client: Client,
    url: String,
    key: HeaderValue,
    pub(crate) format: Format,
    pub(crate) affinity: String,
}

impl Model for Gateway {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        wire::wire_after(request, self.format, &self.affinity, self.previous.as_ref())
    }
    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(self.start(wire, cancel))
    }
}

impl Gateway {
    /// Use the previous distinct request, never another attempt of this one.
    pub fn with_previous(mut self, previous: Option<Receipt>) -> Self {
        self.previous = previous;
        self
    }
    /// Bind the caller's journal sink to this attempt while sharing the same HTTP pool.
    pub fn with_observer(&self, emit: impl Fn(Measurement) + Send + Sync + 'static) -> Self {
        Self {
            client: self.client.clone(),
            previous: self.previous.clone(),
            url: self.url.clone(),
            key: self.key.clone(),
            affinity: self.affinity.clone(),
            format: self.format,
            recorder: Recorder {
                clock: self.recorder.clock.clone(),
                emit: Arc::new(emit),
            },
        }
    }
    /// The base is the API root, with or without a final `/v1`.
    pub fn from_env(
        format: Format,
        affinity: String,
        clock: Arc<dyn Clock>,
        emit: impl Fn(Measurement) + Send + Sync + 'static,
    ) -> Result<Self, ModelError> {
        let read = |name| {
            env::var(name)
                .ok()
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| ModelError::Fatal(format!("Missing {name}")))
        };
        let base = read("ICARUS_BASE_URL")?;
        let key = read("ICARUS_API_KEY")?;
        Self::connect(
            format,
            affinity,
            (&base, &key),
            Recorder {
                clock,
                emit: Arc::new(emit),
            },
        )
    }

    fn connect(
        format: Format,
        affinity: String,
        (root, secret): (&str, &str),
        recorder: Recorder,
    ) -> Result<Self, ModelError> {
        let invalid = || ModelError::Fatal("Invalid model configuration".into());
        let base = root.trim_end_matches('/');
        let base = base.strip_suffix("/v1").unwrap_or(base);
        let (path, prefix) = match format {
            Format::Messages => ("messages", ""),
            Format::Responses => ("responses", "Bearer "),
        };
        let url = format!("{base}/v1/{path}");
        let parsed = reqwest::Url::parse(&url).map_err(|_| invalid())?;
        if !matches!(parsed.scheme(), "https" | "http")
            || parsed.query().is_some()
            || parsed.fragment().is_some()
            || !parsed.username().is_empty()
            || parsed.password().is_some()
        {
            return Err(invalid());
        }
        let mut key = HeaderValue::from_str(&format!("{prefix}{secret}")).map_err(|_| invalid())?;
        key.set_sensitive(true);
        if rustls::crypto::CryptoProvider::get_default().is_none()
            && rustls::crypto::aws_lc_rs::default_provider()
                .install_default()
                .is_err()
            && rustls::crypto::CryptoProvider::get_default().is_none()
        {
            return Err(invalid());
        }
        let client = ClientBuilder::default()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(30))
            .read_timeout(SILENCE)
            .pool_max_idle_per_host(8)
            .build()
            .map_err(|_| invalid())?;
        Ok(Self {
            previous: None,
            client,
            url,
            key,
            format,
            affinity,
            recorder,
        })
    }

    pub(crate) async fn start<'a>(
        &'a self,
        wire: &Wire,
        cancel: &'a Cancel,
    ) -> Result<Box<dyn Answering + 'a>, ModelError> {
        #[derive(serde::Deserialize)]
        struct Header {
            model: String,
        }
        let Header { model } = serde_json::from_slice(&wire.bytes).map_err(|_| malformed())?;
        if wire.ends.last().is_some_and(|&end| end > wire.plain.len()) {
            return Err(malformed());
        }
        let affinity = self.affinity.as_str();
        let asked = model.clone();
        let request = self
            .client
            .post(&self.url)
            .header("content-type", "application/json")
            .header("accept", "text/event-stream")
            .body(wire.bytes.clone());
        let (request, decoder) = match self.format {
            Format::Messages => (
                request
                    .header("x-api-key", &self.key)
                    .header("anthropic-version", "2023-06-01")
                    .header("x-session-affinity", affinity),
                Decoder::Messages(Box::new(Anthropic::new(model))),
            ),
            Format::Responses => (
                request
                    .header("authorization", &self.key)
                    .header("session_id", affinity)
                    .header("x-client-request-id", affinity),
                Decoder::Responses(Responses::new(model)),
            ),
        };
        let attempt = self.recorder.start(asked, self.format);
        let mut response = interruptible(cancel, request.send()).await?;
        if !response.status().is_success() {
            let mut bytes = Vec::new();
            while let Some(chunk) = interruptible(cancel, response.chunk()).await? {
                if bytes.len() + chunk.len() > 65536 {
                    break;
                }
                bytes.extend_from_slice(&chunk);
            }
            let retry = response
                .headers()
                .get(RETRY_AFTER)
                .and_then(|s| s.to_str().ok());
            return Err(classify(
                response.status().as_u16(),
                &serde_json::from_slice(&bytes).unwrap_or(Value::Null),
                retry,
            ));
        }
        Ok(Box::new(Answer {
            attempt: Some(attempt),
            response: Some(response),
            cancel,
            decoder,
            frames: Frames::default(),
            pieces: VecDeque::new(),
        }))
    }
}

async fn interruptible<T>(
    cancel: &Cancel,
    op: impl Future<Output = reqwest::Result<T>>,
) -> Result<T, ModelError> {
    let cancelled = async {
        while !cancel.is_cancelled() {
            tokio::time::sleep(Duration::from_millis(20)).await
        }
    };
    tokio::select! {
        biased;
        ()=cancelled=>Err(ModelError::Cancelled),
        result = tokio::time::timeout(SILENCE, op) => result.map_err(|_| later())?.map_err(transport_error),
    }
}

fn transport_error(error: reqwest::Error) -> ModelError {
    use std::{error::Error, io::ErrorKind};
    if error.is_builder() {
        return ModelError::Fatal("Invalid model configuration".into());
    }
    if error.is_timeout() || error.is_body() || error.is_decode() {
        return later();
    }
    // Connect errors also include permanent TLS failures. Look for the
    // underlying socket error both at connect time and while awaiting headers.
    let mut cause = error.source();
    while let Some(source) = cause {
        if let Some(io) = source.downcast_ref::<std::io::Error>()
            && matches!(
                io.kind(),
                ErrorKind::ConnectionRefused
                    | ErrorKind::ConnectionReset
                    | ErrorKind::ConnectionAborted
                    | ErrorKind::BrokenPipe
                    | ErrorKind::UnexpectedEof
                    | ErrorKind::NotConnected
                    | ErrorKind::NetworkDown
                    | ErrorKind::NetworkUnreachable
                    | ErrorKind::HostUnreachable
                    | ErrorKind::TimedOut
            )
        {
            return later();
        }
        cause = source.source();
    }
    ModelError::Fatal("Model connection failed".into())
}

enum Decoder {
    Messages(Box<Anthropic>),
    Responses(Responses),
}

struct Answer<'a> {
    attempt: Option<SendGuard<'a>>,
    response: Option<Response>,
    cancel: &'a Cancel,
    decoder: Decoder,
    frames: Frames,
    pieces: VecDeque<Piece>,
}

impl Answer<'_> {
    async fn read(&mut self) -> Result<Piece, ModelError> {
        loop {
            if self.cancel.is_cancelled() {
                return Err(ModelError::Cancelled);
            }
            if let Some(piece) = self.pieces.pop_front() {
                return Ok(piece);
            }
            if let Some(raw) = self.frames.ready.pop_front() {
                if raw == "[DONE]" {
                    return Err(later());
                }
                #[derive(serde::Deserialize)]
                struct Event<'a> {
                    r#type: &'a str,
                }
                let event: Event = serde_json::from_str(&raw).map_err(|_| malformed())?;
                if matches!(event.r#type, "error" | "response.failed") {
                    let failure: Value = serde_json::from_str(&raw).map_err(|_| malformed())?;
                    if event.r#type == "response.failed"
                        && let Some(attempt) = &mut self.attempt
                    {
                        let response = &failure["response"];
                        let mut counts = crate::usage::Observations::new(Format::Responses);
                        counts.observe(&response["usage"]);
                        attempt.usage = counts.usage(
                            response["model"].as_str().map(String::from),
                            response["account"].as_str().map(String::from),
                        );
                    }
                    return Err(classify(200, &failure, None));
                }
                self.pieces = match &mut self.decoder {
                    Decoder::Messages(d) => d.event(&raw)?,
                    Decoder::Responses(d) => d.event(&raw)?,
                }
                .into();
                if let Some(attempt) = &mut self.attempt {
                    for piece in &self.pieces {
                        match piece {
                            Piece::Text(_) | Piece::Block(_) => attempt.received(),
                            Piece::Usage(usage) => attempt.usage = usage.clone(),
                            Piece::End(_) => {}
                        }
                    }
                }
                continue;
            }
            let response = self.response.as_mut().ok_or_else(later)?;
            let bytes = interruptible(self.cancel, response.chunk())
                .await?
                .ok_or_else(later)?;
            self.frames.feed(&bytes)?;
        }
    }
}

impl Answering for Answer<'_> {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async {
            self.response.as_ref()?;
            let result = self.read().await;
            if matches!(result, Err(_) | Ok(Piece::End(_))) {
                self.response = None;
                self.attempt = None
            }
            Some(result)
        })
    }
}
