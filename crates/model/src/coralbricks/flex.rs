// SPDX-License-Identifier: AGPL-3.0-only
//! Flex runs a background response when the service has room. A request that did
//! not start within two hours fails without a charge. The service keeps an
//! answer for 30 days unless it is deleted.
use super::MAX_OUTPUT;
use crate::live::http_client;
use psys_outlets::{
    BoxFuture, Cancel, PortError,
    delayed::{Delayed, DelayedError, DelayedWork, Progress, Ticket},
    wire::delayed_cache_key,
};
use psys_types::Usage;
use reqwest::{Client, Method, RequestBuilder, header::HeaderValue};
use serde_json::{Value, json};
use std::time::Duration;

/// Every call is short, because none of them waits for the work.
const ANSWER: Duration = Duration::from_secs(60);
const CONNECT: Duration = Duration::from_secs(30);
/// An account with too many requests in flight frees a place quickly.
const CROWDED_MS: u64 = 2_000;
const MAX_REPLY: usize = 16 * 1024 * 1024;

/// It has no `Debug`, because it holds the key.
#[derive(Clone)]
pub struct Flex {
    client: Client,
    url: String,
    key: HeaderValue,
}

struct Reply {
    status: u16,
    retry_ms: Option<u64>,
    body: Value,
}

impl Flex {
    pub(super) fn open(origin: &str, key: &str) -> Result<Self, PortError> {
        let invalid = || PortError("Invalid CoralBricks configuration".into());
        let url = format!("{origin}/v1/responses");
        let parsed = reqwest::Url::parse(&url).map_err(|_| invalid())?;
        let client = http_client(&parsed).and_then(|client| {
            let client = client.connect_timeout(CONNECT).timeout(ANSWER);
            client.build().ok()
        });
        let mut key = HeaderValue::from_str(&format!("Bearer {key}")).map_err(|_| invalid())?;
        key.set_sensitive(true);
        Ok(Self {
            client: client.ok_or_else(invalid)?,
            url,
            key,
        })
    }

    /// A ticket becomes part of an address, so it must be one plain word.
    fn at(&self, ticket: &Ticket, rest: &str) -> Result<String, DelayedError> {
        let id = &ticket.0;
        let plain = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-');
        if id.is_empty() || id.len() > 256 || !id.bytes().all(plain) {
            return Err(DelayedError::Gone);
        }
        Ok(format!("{}/{id}{rest}", self.url))
    }

    async fn send(
        &self,
        method: Method,
        url: &str,
        cancel: &Cancel,
        with: impl FnOnce(RequestBuilder) -> RequestBuilder,
    ) -> Result<Reply, DelayedError> {
        if cancel.is_cancelled() {
            return Err(DelayedError::Cancelled);
        }
        let request = self.client.request(method, url);
        let request = with(request.header("authorization", &self.key));
        let exchange = async {
            let mut response = request.send().await.map_err(|error| {
                // Without a connection nothing can have arrived.
                if error.is_connect() {
                    DelayedError::Later { after_ms: None }
                } else {
                    DelayedError::Unknown
                }
            })?;
            let status = response.status().as_u16();
            let wait = crate::stencil::wait(response.headers());
            let mut bytes = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(|_| DelayedError::Unknown)? {
                if bytes.len() + chunk.len() > MAX_REPLY {
                    return Err(DelayedError::Unknown);
                }
                bytes.extend_from_slice(&chunk);
            }
            Ok(Reply {
                status,
                retry_ms: wait.and_then(|wait| u64::try_from(wait.as_millis()).ok()),
                body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
            })
        };
        tokio::select! {
            biased;
            () = cancel.cancelled() => Err(DelayedError::Unknown),
            reply = exchange => reply,
        }
    }
}

/// What a refusal says. Nothing was accepted in any of these cases except an
/// unexplained server fault.
fn refusal(reply: &Reply) -> DelayedError {
    let code = reply.body["error"]["code"].as_str().unwrap_or_default();
    let later = |after_ms| DelayedError::Later { after_ms };
    match (reply.status, code) {
        (_, "insufficient_credits") | (402, _) => {
            DelayedError::Refused("CoralBricks has no credits left.")
        }
        (_, "flex_subscription_key") => {
            DelayedError::Refused("Flex needs a pay-as-you-go key of CoralBricks.")
        }
        (_, "flex_not_enabled") => {
            DelayedError::Refused("Flex is not enabled for this CoralBricks account.")
        }
        (_, "flex_model_unsupported") => DelayedError::Refused("Flex does not run this model."),
        (_, "concurrency_limit") => later(reply.retry_ms.or(Some(CROWDED_MS))),
        (_, "overloaded" | "flex_unavailable") | (425 | 429, _) => later(reply.retry_ms),
        (401 | 403, _) => DelayedError::Refused("CoralBricks refused the key."),
        (404 | 410, _) => DelayedError::Gone,
        (400..500, _) => DelayedError::Refused("CoralBricks refused this request."),
        _ => DelayedError::Unknown,
    }
}

fn usage(body: &Value) -> Usage {
    let counts = &body["usage"];
    let read = counts["input_tokens_details"]["cached_tokens"].as_u64();
    let input = counts["input_tokens"].as_u64();
    Usage {
        input: input.map(|all| all.saturating_sub(read.unwrap_or(0))),
        cache_read: read,
        output: counts["output_tokens"].as_u64(),
        model: body["model"].as_str().map(Into::into),
        ..Usage::default()
    }
}

fn text(body: &Value) -> Option<String> {
    let parts = body["output"].as_array()?.iter();
    let parts = parts.filter(|item| item["type"] == "message");
    let parts = parts.flat_map(|item| item["content"].as_array().into_iter().flatten());
    let parts = parts.filter(|part| part["type"] == "output_text");
    let text: String = parts.filter_map(|part| part["text"].as_str()).collect();
    Some(text).filter(|text| !text.is_empty())
}

/// `None` if the reply does not say how the work stands.
fn progress(body: &Value) -> Option<Progress> {
    let failed = |code: &str| Progress::Failed {
        code: code.into(),
        usage: usage(body),
    };
    Some(match body["status"].as_str()? {
        "queued" => Progress::Queued,
        "in_progress" => Progress::Running,
        "cancelled" => Progress::Cancelled,
        "completed" => match text(body) {
            Some(text) => Progress::Done {
                text,
                usage: usage(body),
            },
            None => failed("empty_answer"),
        },
        "incomplete" => failed("incomplete"),
        "failed" => {
            let code = body["error"]["code"].as_str().unwrap_or("failed");
            // Only a plain word. Anything else could carry provider text.
            let word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
            let plain = code.len() <= 64 && code.bytes().all(word);
            failed(if plain { code } else { "failed" })
        }
        _ => return None,
    })
}

impl Delayed for Flex {
    fn submit<'a>(
        &'a self,
        work: &'a DelayedWork,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Ticket, DelayedError>> {
        Box::pin(async move {
            if work.model.trim().is_empty() || !(1..=MAX_OUTPUT).contains(&work.max_output) {
                return Err(DelayedError::Refused("This request cannot be sent."));
            }
            // The service refuses `store: false` here, so the field is absent.
            let mut body = json!({
                "model": work.model,
                "input": work.input,
                "max_output_tokens": work.max_output,
                "background": true,
                "service_tier": "flex",
            });
            if !work.instructions.is_empty() {
                body["instructions"] = work.instructions.as_str().into();
            }
            if !work.effort.is_empty() {
                body["reasoning"] = json!({"effort": work.effort});
            }
            if let Some(key) = delayed_cache_key(work) {
                body["prompt_cache_key"] = key.into();
            }
            let bytes = body.to_string();
            let reply = self
                .send(Method::POST, &self.url, cancel, |request| {
                    request
                        .header("content-type", "application/json")
                        .body(bytes)
                })
                .await?;
            if !(200..300).contains(&reply.status) {
                return Err(match refusal(&reply) {
                    // There is no ticket yet that could be gone.
                    DelayedError::Gone => {
                        DelayedError::Refused("CoralBricks refused this request.")
                    }
                    error => error,
                });
            }
            let id = reply.body["id"].as_str().unwrap_or_default();
            let ticket = Ticket(id.into());
            // Accepted, but nobody could ask for it under this name.
            self.at(&ticket, "").map_err(|_| DelayedError::Unknown)?;
            Ok(ticket)
        })
    }

    fn look<'a>(
        &'a self,
        ticket: &'a Ticket,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Progress, DelayedError>> {
        Box::pin(async move {
            let url = self.at(ticket, "")?;
            let reply = self.send(Method::GET, &url, cancel, |r| r).await?;
            if !(200..300).contains(&reply.status) {
                return Err(refusal(&reply));
            }
            progress(&reply.body).ok_or(DelayedError::Unknown)
        })
    }

    fn cancel<'a>(
        &'a self,
        ticket: &'a Ticket,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Progress, DelayedError>> {
        Box::pin(async move {
            let url = self.at(ticket, "/cancel")?;
            let reply = self.send(Method::POST, &url, cancel, |r| r).await?;
            if !(200..300).contains(&reply.status) {
                return Err(refusal(&reply));
            }
            match progress(&reply.body) {
                Some(progress) => Ok(progress),
                // The reply need not describe the work.
                None => self.look(ticket, cancel).await,
            }
        })
    }

    fn forget<'a>(
        &'a self,
        ticket: &'a Ticket,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<(), DelayedError>> {
        Box::pin(async move {
            let url = self.at(ticket, "")?;
            let reply = self.send(Method::DELETE, &url, cancel, |r| r).await?;
            if (200..300).contains(&reply.status) {
                return Ok(());
            }
            match refusal(&reply) {
                DelayedError::Gone => Ok(()),
                error => Err(error),
            }
        })
    }
}
