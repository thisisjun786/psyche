// SPDX-License-Identifier: AGPL-3.0-only
//! RIYA translates one core-selected Responses request into one Chat Completions call.
mod chat;
pub mod keychain;
pub(super) mod request;

use super::{Measurement, SendGuard, Thought, failure::malformed, subscription::grok::same_model};
use psys_types::{ModelError, Usage};
use serde_json::Value;
use std::sync::Arc;

pub(super) use chat::Chat;

/// The end of the root of Google's own Chat Completions endpoint for Gemini API
/// keys. It has no `/v1` before the path.
const GOOGLE: &str = "/v1beta/openai";

/// Whether a root is Google's. Like any other root, it may end in `/v1`.
pub(crate) fn is_google(root: &str) -> bool {
    let root = root.trim_end_matches('/');
    root.strip_suffix("/v1").unwrap_or(root).ends_with(GOOGLE)
}

/// Gateways speak the same protocol, but take other files.
fn is_openai(root: &str) -> bool {
    reqwest::Url::parse(root).is_ok_and(|url| url.host_str() == Some("api.openai.com"))
}

/// CoralBricks takes `none` as an effort level. Its lowest tier can think
/// unless a request says so, and no model there takes a token budget.
fn is_coral(root: &str) -> bool {
    let host = reqwest::Url::parse(crate::coralbricks::ORIGIN).ok();
    let url = reqwest::Url::parse(root).ok();
    url.zip(host)
        .is_some_and(|(url, known)| url.host_str() == known.host_str())
}

/// References say where RIYA finds a key. They are never external gateway
/// credentials themselves.
pub(crate) fn is_reference(credential: &str) -> bool {
    key_path(credential).is_some() || keychain::Entry::from_reference(credential).is_some()
}

fn key_path(reference: &str) -> Option<&str> {
    reference
        .strip_prefix("RIYA_FILE:")
        .or_else(|| reference.strip_prefix("riya-file:"))
}

/// Resolve a reference once, before any attempt, so a retry cannot change
/// accounts.
pub(crate) fn load_key(reference: &str) -> Result<String, ModelError> {
    if let Some(entry) = keychain::Entry::from_reference(reference) {
        return entry
            .and_then(|entry| entry.key())
            .map_err(|why| ModelError::Fatal(format!("Invalid Rhea key: {why}")));
    }
    load_file(key_path(reference).unwrap_or_default())
}

fn load_file(path: &str) -> Result<String, ModelError> {
    use std::{fs, io::Read, path::Path};
    let invalid = || {
        ModelError::Fatal(
            "Invalid Rhea key file. RIYA_FILE: takes the absolute path of a readable file that holds only the key"
                .into(),
        )
    };
    let path = Path::new(path);
    if !path.is_absolute() || !path.is_file() {
        return Err(invalid());
    }
    const MAX_KEY_BYTES: u64 = 16384;
    let mut contents = String::new();
    fs::File::open(path)
        .and_then(|file| file.take(MAX_KEY_BYTES + 1).read_to_string(&mut contents))
        .map_err(|_| invalid())?;
    let key = contents.trim_end_matches(['\r', '\n']);
    if contents.len() as u64 > MAX_KEY_BYTES
        || key.is_empty()
        || !key.bytes().all(|b| b.is_ascii_graphic())
    {
        return Err(invalid());
    }
    Ok(key.into())
}

/// A provider's cumulative bill for one attempt, including interrupted attempts.
/// The core can turn `measurement` into its regular journal receipt and retain
/// the inclusive prompt count and exact decimal charge alongside it.
pub struct RiyaReceipt {
    pub measurement: Measurement,
    pub prompt_tokens: Option<u64>,
    /// Provider-reported USD. Missing charges stay unknown even on errors.
    pub cost_usd: Option<String>,
}

#[derive(Clone)]
pub(super) struct Riya {
    pub account: String,
    pub provider: String,
    pub emit: Option<Arc<dyn Fn(RiyaReceipt) + Send + Sync>>,
    /// Whether xAI's variations of Chat Completions apply.
    pub grok: bool,
    /// Whether Stencil Cloud's names of models apply.
    pub stencil: bool,
    /// Which optional fields the provider takes.
    pub takes: request::Takes,
    /// Whether this is Google's own endpoint.
    pub google: bool,
    /// Whether this is OpenAI's own endpoint.
    pub openai: bool,
    /// Where to note that the service is away, for a host with another route.
    pub rest: Option<crate::stencil::Rest>,
}

impl Riya {
    pub(super) fn new(base: &str, account: String) -> Self {
        use sha2::{Digest, Sha256};
        // Scope opaque replay to this endpoint and account without recording the URL.
        let route = Sha256::new()
            .chain_update(base)
            .chain_update([0])
            .chain_update(&account)
            .finalize();
        Self {
            account,
            provider: format!("riya-{}", base16ct::lower::encode_string(&route)),
            emit: None,
            grok: false,
            stencil: false,
            takes: request::Takes {
                effort_only: is_google(base) || is_coral(base),
                cache_key: is_coral(base),
            },
            google: is_google(base),
            openai: is_openai(base),
            rest: None,
        }
    }
}

pub(super) struct Billing<'a> {
    pub(super) route: &'a Riya,
    pub(super) prompt: Option<u64>,
    pub(super) cost: Option<String>,
}

impl Billing<'_> {
    pub(super) fn finish(self, measurement: &Measurement) {
        if let Some(emit) = &self.route.emit {
            emit(RiyaReceipt {
                measurement: measurement.clone(),
                prompt_tokens: self.prompt.or_else(|| {
                    let usage = &measurement.usage;
                    usage.input?.checked_add(usage.cache_read?)
                }),
                cost_usd: self.cost,
            });
        }
    }

    fn observe(&mut self, usage: &mut Usage, value: &Value) {
        let prompt = value["prompt_tokens"].as_u64();
        let hits = value["prompt_tokens_details"]["cached_tokens"]
            .as_u64()
            .or_else(|| value["prompt_cache_hit_tokens"].as_u64());
        usage.cache_read = hits.or(usage.cache_read);
        if let Some(misses) = value["prompt_cache_miss_tokens"].as_u64() {
            // A fresh plain count supersedes any earlier total. Derive a
            // missing total only at the end, as hits can arrive separately.
            usage.input = Some(misses);
            self.prompt = prompt;
        } else if prompt.is_some() || hits.is_some() {
            self.prompt = prompt.or(self.prompt);
            usage.input = self
                .prompt
                .zip(usage.cache_read)
                .and_then(|(total, read)| total.checked_sub(read))
                .or(usage.input);
        }
        usage.output = value["completion_tokens"].as_u64().or(usage.output);
        // xAI leaves reasoning out of the completion count, not out of the total.
        if self.route.grok
            && let Some(total) = value["total_tokens"].as_u64()
            && let Some(output) = prompt.and_then(|prompt| total.checked_sub(prompt))
        {
            usage.output = Some(output);
        }
        for reported in [&value["cost_usd"], &value["cost"]] {
            let amount = match reported {
                Value::Number(number) => number.to_string(),
                Value::String(text) if text.parse::<serde_json::Number>().is_ok() => text.clone(),
                _ => continue,
            };
            if !amount.starts_with('-') {
                self.cost = Some(amount);
                break;
            }
        }
    }
}

impl<'a> SendGuard<'a> {
    pub(super) fn bind_riya(&mut self, route: &'a Riya) {
        self.usage.account = Some(route.account.clone());
        self.billing = Some(Billing {
            route,
            prompt: None,
            cost: None,
        });
    }

    /// Read usage before validating the rest of the event. A failed answer
    /// may still have been billed. Never accept identities from a substitute.
    pub(super) fn observe_chat(&mut self, event: &Value) -> Result<(), ModelError> {
        let billing = self.billing.as_mut().ok_or_else(malformed)?;
        for value in [&event["usage"], &event["error"]["usage"]] {
            if value.is_object() {
                billing.observe(&mut self.usage, value);
            }
        }
        let counts = &event["usage"]["completion_tokens_details"]["reasoning_tokens"];
        // Providers name streamed thinking differently. Only the first name is
        // replayed, but each one shows that the model was thinking.
        let delta = &event["choices"][0]["delta"];
        let seen = ["reasoning_content", "reasoning", "reasoning_details"]
            .iter()
            .any(|name| match &delta[*name] {
                Value::Null => false,
                Value::String(text) => !text.is_empty(),
                Value::Array(parts) => !parts.is_empty(),
                _ => true,
            });
        self.thought.merge(Thought {
            tokens: counts.as_u64(),
            seen,
        });
        let same = match event["model"].as_str() {
            Some(name) if billing.route.grok => same_model(&self.model, name),
            Some(name) if billing.route.stencil => crate::stencil::answers_for(&self.model, name),
            Some(name) => name == self.model,
            None => event["model"].is_null(),
        };
        if !same || (!event["account"].is_null() && event["account"] != billing.route.account) {
            return Err(ModelError::Fatal(
                "Rhea received a different model or account".into(),
            ));
        }
        if event["model"].is_string() {
            self.usage.model = Some(self.model.clone());
        }
        Ok(())
    }
}
