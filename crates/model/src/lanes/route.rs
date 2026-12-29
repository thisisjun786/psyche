// SPDX-License-Identifier: MIT
//! Where a request goes, on whose account and under which limits.
use super::{Attempt, Fault};
use crate::live::{Clock, check_json, http_client, is_reference, load_key, loopback};
use psyche_outlets::{
    Cancel, PortError, Screen,
    budget::{Allowance, Task},
    capability::{
        Capability, InvalidRoute, Lane, Reason, Record, Refusal, RouteKey, RouteKind, public_name,
    },
    receipt::Receipts,
};
use reqwest::{Client, RequestBuilder, Url, header::HeaderValue};
use std::{sync::Arc, time::Duration};

/// One provider account chosen by the host. It has no `Debug`, because it can
/// hold a key.
#[derive(Clone)]
pub struct Settings {
    /// The API root, with or without its version.
    pub url: String,
    /// The key, an absolute `RIYA_FILE:` or a `RIYA_KEYCHAIN:` reference. Only
    /// a server on this computer works without one.
    pub key: Option<String>,
    /// A public label for the key, recorded in receipts.
    pub account: String,
    pub model: String,
}

/// A connection for one model. Clones share the HTTP pool.
///
/// Without [`Route::verified`] it sends nothing but trials.
#[derive(Clone)]
pub struct Route {
    pub(super) client: Client,
    pub(super) root: Url,
    pub(super) key: Option<String>,
    pub(super) account: String,
    pub(super) model: String,
    pub(super) clock: Arc<dyn Clock>,
    pub(super) receipts: Receipts,
    pub(super) wait: Duration,
    screen: Arc<dyn Screen>,
    budget: Option<(Arc<dyn Allowance>, Task)>,
    record: Option<Arc<Record>>,
    trial: bool,
}

const INVALID: &str = "Invalid provider configuration";

/// An address that can receive a key.
pub(crate) fn address(url: &str) -> Option<Url> {
    let url = Url::parse(url).ok()?;
    let secure = url.scheme() == "https" || url.scheme() == "http" && loopback(&url);
    let plain = url.query().is_none()
        && url.fragment().is_none()
        && url.username().is_empty()
        && url.password().is_none();
    (secure && plain).then_some(url)
}

/// The key itself, read once, so that a later change of the reference cannot
/// change accounts.
pub(crate) fn secret(key: &str) -> Result<String, PortError> {
    let key = if is_reference(key) {
        load_key(key).map_err(|error| match error {
            psyche_types::ModelError::Fatal(why) => PortError(why),
            _ => PortError(INVALID.into()),
        })?
    } else {
        key.to_owned()
    };
    if key.is_empty() || !key.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(PortError(INVALID.into()));
    }
    Ok(key)
}

pub(crate) fn key_header(prefix: &str, key: &str) -> Option<HeaderValue> {
    let mut value = HeaderValue::from_str(&format!("{prefix}{key}")).ok()?;
    value.set_sensitive(true);
    Some(value)
}

/// Whether the probe behind a record ran on this very route. A registration
/// that moved to another address has to be probed again before it counts here.
pub(crate) fn same_record(record: &Record, here: &RouteKey) -> bool {
    [&record.probed.route, &record.current.route]
        .into_iter()
        .all(|known| known.same_place(here))
}

/// Undo percent encoding, also if it was applied more than once.
fn plain(address: &str) -> String {
    let mut text = address.as_bytes().to_vec();
    loop {
        let (mut next, mut at) = (Vec::with_capacity(text.len()), 0);
        while at < text.len() {
            let digit = |at: usize| char::from(*text.get(at)?).to_digit(16);
            match (text[at], digit(at + 1), digit(at + 2)) {
                (b'%', Some(high), Some(low)) => {
                    next.push((high * 16 + low) as u8);
                    at += 3;
                }
                (byte, ..) => {
                    next.push(byte);
                    at += 1;
                }
            }
        }
        // Each round shortens the text, so this ends.
        if next.len() == text.len() {
            return String::from_utf8_lossy(&next).into_owned();
        }
        text = next;
    }
}

impl Route {
    /// This reads the key but sends nothing. `screen` sees every text before
    /// it is sent, and `receipts` hears about every send.
    ///
    /// # Errors
    /// Fails if a setting is invalid or the key cannot be read.
    pub fn open(
        settings: &Settings,
        screen: Arc<dyn Screen>,
        clock: Arc<dyn Clock>,
        receipts: Receipts,
    ) -> Result<Self, PortError> {
        let invalid = || PortError(INVALID.into());
        let root = address(&settings.url).ok_or_else(invalid)?;
        let key = settings.key.as_deref().map(secret).transpose()?;
        if !public_name(&settings.model)
            || !public_name(&settings.account)
            || (key.is_none() && !loopback(&root))
        {
            return Err(invalid());
        }
        if let Some(key) = &key
            && [root.as_str(), &settings.model, &settings.account]
                .iter()
                .any(|text| text.contains(key.as_str()))
        {
            return Err(invalid());
        }
        Ok(Self {
            client: http_client(&root)
                .and_then(|client| client.build().ok())
                .ok_or_else(invalid)?,
            root,
            key,
            account: settings.account.clone(),
            model: settings.model.clone(),
            clock,
            receipts,
            wait: Duration::from_secs(60),
            screen,
            budget: None,
            record: None,
            trial: false,
        })
    }

    /// Admit every send to this budget before it leaves.
    #[must_use]
    pub fn metered(mut self, budget: Arc<dyn Allowance>, task: Task) -> Self {
        self.budget = Some((budget, task));
        self
    }

    /// Allow what this record verifies. It has to belong to this exact route.
    #[must_use]
    pub fn verified(mut self, record: Arc<Record>) -> Self {
        self.record = Some(record);
        self
    }

    /// The longest one request may take.
    #[must_use]
    pub const fn waiting(mut self, wait: Duration) -> Self {
        self.wait = wait;
        self
    }

    pub(super) fn for_trial(&self) -> Self {
        let mut route = self.clone();
        route.trial = true;
        route
    }

    /// Describe this route for a registration.
    pub(super) fn route_key(&self, lane: Lane, protocol: &str) -> Result<RouteKey, InvalidRoute> {
        let route = RouteKey {
            lane,
            route_kind: RouteKind::Api,
            api_protocol: protocol.into(),
            provider_or_endpoint: RouteKey::endpoint(self.root.as_str())?,
            client_version: None,
            model_id: self.model.clone(),
        };
        route.check()?;
        Ok(route)
    }

    pub(super) fn permit(
        &self,
        lane: Lane,
        protocol: &str,
        options: &[Capability],
    ) -> Result<(), Refusal> {
        if self.trial {
            return Ok(());
        }
        let here = self.route_key(lane, protocol).ok();
        let record = self.record.as_ref();
        match record.filter(|record| here.is_some_and(|here| same_record(record, &here))) {
            Some(record) => record.allow(options),
            None => Err(Refusal {
                lane,
                option: options
                    .first()
                    .cloned()
                    .unwrap_or(Capability::Unknown(lane)),
                reason: Reason::Unregistered,
            }),
        }
    }

    pub(super) fn reveals(&self, text: &str) -> bool {
        self.key.as_ref().is_some_and(|key| text.contains(key))
    }

    /// An address can spell the key in percent codes.
    pub(super) fn address_reveals(&self, address: &Url) -> bool {
        // The host's own address can be one of its protected values.
        let rest = &format!("{}?{}", address.path(), address.query().unwrap_or_default());
        self.reveals(address.as_str()) || self.hides()(rest) || self.hides()(&plain(rest))
    }

    /// Whether a text from a provider repeats the key or a protected value.
    pub(super) fn hides(&self) -> super::Hides {
        let (key, screen) = (self.key.clone(), self.screen.clone());
        Arc::new(move |text| {
            key.as_ref().is_some_and(|key| text.contains(key)) || screen.holds(text)
        })
    }

    pub(super) fn clean(&self, text: &str) -> Result<String, Fault> {
        self.screen.clean(text).ok_or(Fault::Protected)
    }

    pub(super) fn clean_all(&self, texts: &[String]) -> Result<Vec<String>, Fault> {
        let clean: Vec<_> = texts
            .iter()
            .map(|text| self.clean(text))
            .collect::<Result<_, _>>()?;
        // Neighbors can hold the two halves of a protected value.
        let joined = clean.concat();
        if self.hides()(&joined) {
            return Err(Fault::Protected);
        }
        Ok(clean)
    }

    /// The final body. It must not repeat the key.
    pub(super) fn body(&self, value: &serde_json::Value) -> Result<String, Fault> {
        let body = value.to_string();
        if let Some(key) = &self.key {
            check_json(&body, key).map_err(|_| Fault::Protected)?;
        }
        Ok(body)
    }

    /// `path` starts with its version, which the root may already end with.
    pub(super) fn path(&self, path: &str) -> Url {
        let mut url = self.root.clone();
        let root = url.path().trim_end_matches('/');
        let version = path.split('/').next().unwrap_or_default();
        let root = root.strip_suffix(version).unwrap_or(root);
        url.set_path(&format!("{}/{path}", root.trim_end_matches('/')));
        url
    }

    pub(super) fn bearer(&self, request: RequestBuilder) -> RequestBuilder {
        self.header(request, "authorization", "Bearer ")
    }

    pub(super) fn header(
        &self,
        request: RequestBuilder,
        name: &'static str,
        prefix: &str,
    ) -> RequestBuilder {
        match self.key.as_ref().and_then(|key| key_header(prefix, key)) {
            Some(value) => request.header(name, value),
            None => request,
        }
    }

    pub(super) fn begin(&self, lane: Lane) -> Result<Attempt, Fault> {
        let permit = match &self.budget {
            Some((budget, task)) => Some(budget.clone().admit(*task).map_err(Fault::Deferred)?),
            None => None,
        };
        let (model, account) = (self.model.clone(), self.account.clone());
        let (clock, receipts) = (self.clock.clone(), self.receipts.clone());
        Ok(Attempt::new(lane, model, account, self.hides(), clock, receipts).admitted(permit))
    }

    /// One request that has no use once its caller is gone.
    pub(super) async fn ask(
        &self,
        attempt: &mut Attempt,
        request: RequestBuilder,
        limit: usize,
        cancel: &Cancel,
    ) -> Result<super::Reply, Fault> {
        use psyche_outlets::receipt::Outcome;
        let reply = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(Fault::Cancelled),
            reply = tokio::time::timeout(self.wait, super::fetch(request, limit)) => reply,
        };
        attempt.receipt.outcome = Outcome::Failed;
        let reply = match reply {
            Ok(Ok(reply)) => reply,
            Ok(Err(super::Lost::Unsent)) => {
                attempt.unsent();
                return Err(Fault::Later);
            }
            Ok(Err(super::Lost::Unknown)) | Err(_) => {
                attempt.receipt.outcome = Outcome::Unknown;
                return Err(Fault::Later);
            }
        };
        attempt.receipt.provider_request_id = reply.id.clone();
        if !(200..300).contains(&reply.status) {
            // A failure can still report what it cost.
            let usage = &reply.json()["usage"];
            attempt.read(&usage["total_tokens"]);
            attempt.receipt.cost_usd = super::decimal(&usage["cost"]);
            let fault = super::fault(&reply);
            if super::refused_unbilled(reply.status) {
                attempt.rejected();
            } else {
                attempt.receipt.outcome = Outcome::Unknown;
            }
            if fault == Fault::Rejected {
                attempt.receipt.outcome = Outcome::Refused;
            }
            return Err(fault);
        }
        Ok(reply)
    }
}
