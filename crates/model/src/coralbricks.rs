// SPDX-License-Identifier: AGPL-3.0-only
//! CoralBricks, an optional service with two tiers for background work. Value
//! answers over Chat Completions at once or after a short queue. Flex takes a
//! request, works on it for up to hours and keeps the answer until somebody
//! asks. The host decides whether to use either.
use crate::{
    Clock, Connection, Gateway,
    lanes::{address, secret},
    stencil::Rest,
};
use psys_outlets::{PortError, model::ModelError, thinking::Protocol, usage::Measurement};
use serde_json::Value;
use std::{sync::Arc, time::Duration};

mod flex;
pub use flex::Flex;

pub const ORIGIN: &str = "https://inference.coralbricks.ai";
/// The cheap tier. It waits up to two minutes for a place before it gives up.
pub const VALUE: &str = "deepseek-v4.1-flash-value";
/// The ordinary tier, which Flex also runs.
pub const STANDARD: &str = "deepseek-v4.1-flash";
/// The models this build knows there. Each reads 1,048,576 tokens.
pub const MODELS: [&str; 6] = [
    STANDARD,
    VALUE,
    "deepseek-v4.1-flash-fast",
    "deepseek-v4.1-flash-abliterated",
    "deepseek-v4.1-flash-abliterated-value",
    "deepseek-v4.1-flash-abliterated-fast",
];
/// The most output tokens of one answer, thinking included.
pub const MAX_OUTPUT: u32 = 384_000;
/// The least that one send to Value has to be allowed: its whole queue and
/// the start of an answer. A shorter limit cuts the connection before the
/// service can say that it is full.
pub const PATIENCE: Duration = Duration::from_secs(180);
/// The label of the key in receipts.
const ACCOUNT: &str = "coralbricks";

/// How long to leave a service alone that had no place for two minutes.
const FULL: Duration = Duration::from_secs(5 * 60);
/// Somebody has to add credits first.
const SPENT: Duration = Duration::from_secs(10 * 60);

/// One account. It has no `Debug`, because it holds the key.
#[derive(Clone)]
pub struct Coral {
    origin: String,
    key: String,
    rest: Rest,
}

/// The same account at the same place.
impl PartialEq for Coral {
    fn eq(&self, other: &Self) -> bool {
        (&self.origin, &self.key) == (&other.origin, &other.key)
    }
}

impl Eq for Coral {}

impl Coral {
    /// The key itself, a `RIYA_FILE:` or a `RIYA_KEYCHAIN:` reference, which is
    /// read here once. `url` is another server, with or without a final `/v1`.
    ///
    /// # Errors
    /// Fails if the key cannot be read or must not be sent to this address.
    pub fn new(key: &str, url: Option<&str>) -> Result<Self, PortError> {
        let origin = url.unwrap_or(ORIGIN).trim_end_matches('/');
        let origin = origin.strip_suffix("/v1").unwrap_or(origin);
        address(origin).ok_or_else(|| PortError("Invalid CoralBricks address".into()))?;
        Ok(Self {
            origin: origin.trim_end_matches('/').into(),
            key: secret(key)?,
            rest: Rest::default(),
        })
    }

    /// The key itself, for a host that has to mask it.
    #[must_use]
    pub fn hidden(&self) -> &str {
        &self.key
    }

    /// Whether the last answers said to stay away: no credits, no place, a
    /// refused key or no connection. Every clone knows.
    #[must_use]
    pub fn resting(&self) -> bool {
        self.rest.resting()
    }

    /// Open Chat Completions for the [`MODELS`]. It is an ordinary `Gateway`,
    /// so the core still chooses what answers after a failure.
    ///
    /// # Errors
    /// Fails if the address does not work with this key.
    pub fn chat(
        &self,
        affinity: String,
        clock: Arc<dyn Clock>,
        emit: impl Fn(Measurement) + Send + Sync + 'static,
    ) -> Result<Gateway, ModelError> {
        let connection = Connection {
            protocol: Protocol::Chat,
            url: self.origin.clone(),
            key: self.key.clone(),
            account: ACCOUNT.into(),
        };
        Gateway::open_coral(&connection, self.rest.clone(), affinity, clock, emit)
    }

    /// Open the tier for work that can wait for hours.
    ///
    /// # Errors
    /// Fails if the address does not work with this key.
    pub fn flex(&self) -> Result<Flex, PortError> {
        Flex::open(&self.origin, &self.key)
    }
}

/// Note what a refusal says about the next request. A full account frees a
/// place within seconds, and a wrong request says nothing about another one.
pub(crate) fn pause(rest: &Rest, status: u16, body: &Value) {
    let code = body["error"]["code"].as_str().unwrap_or_default();
    match (status, code) {
        (_, "insufficient_credits") | (402, _) => rest.after(Some(402), Some(SPENT)),
        (_, "overloaded") => rest.after(Some(503), Some(FULL)),
        (401 | 403, _) => rest.after(Some(status), None),
        (500.., _) => rest.after(Some(status), None),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_account_needs_a_usable_key_and_a_safe_address() {
        let at = |url| Coral::new("coral-secret", url).map(|coral| coral.origin);
        assert_eq!(at(None).ok().unwrap(), ORIGIN);
        let other = at(Some("https://eu.coral.example/v1/"));
        assert_eq!(other.ok().unwrap(), "https://eu.coral.example");
        assert!(at(Some("http://coral.example")).is_err());
        assert!(Coral::new("two words", None).is_err());
    }

    #[test]
    fn only_a_service_that_is_away_gets_a_rest() {
        for (status, code, rests) in [
            (429, "insufficient_credits", true),
            (503, "overloaded", true),
            (500, "internal_error", true),
            (401, "invalid_api_key", true),
            (429, "concurrency_limit", false),
            (429, "rate_limit_exceeded", false),
            (400, "unsupported_value", false),
        ] {
            let rest = Rest::default();
            pause(&rest, status, &json!({"error":{"code":code}}));
            assert_eq!(rest.resting(), rests, "{code}");
        }
    }
}
