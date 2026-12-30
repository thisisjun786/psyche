// SPDX-License-Identifier: AGPL-3.0-only
//! Where a request goes, on whose account and under which limits.
use super::{Attempt, Fault};
use crate::live::{Clock, http_client, is_reference, load_key, loopback};
use psys_outlets::{
    Cancel, PortError,
    budget::{Allowance, Task},
    capability::{
        Capability, InvalidRoute, Lane, Reason, Record, Refusal, RouteKey, RouteKind, public_name,
    },
    receipt::Receipts,
};
use reqwest::{Client, RequestBuilder, Url, header::HeaderValue};
use serde_json::Value;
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
            psys_types::ModelError::Fatal(why) => PortError(why),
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

impl Route {
    /// This reads the key but sends nothing. `receipts` hears about every send.
    ///
    /// # Errors
    /// Fails if a setting is invalid or the key cannot be read.
    pub fn open(
        settings: &Settings,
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

    /// For [`Subject`](psys_outlets::capability::Subject): a stored registration
    /// holds no key. Requests and answers are not checked.
    pub(super) fn reveals(&self, text: &str) -> bool {
        self.key.as_ref().is_some_and(|key| text.contains(key))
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
        Ok(Attempt::new(lane, model, account, clock, receipts).admitted(permit))
    }

    /// One request that has no use once its caller is gone.
    pub(super) async fn ask(
        &self,
        attempt: &mut Attempt,
        request: RequestBuilder,
        limit: usize,
        bill: impl FnOnce(&mut Attempt, &Value),
        cancel: &Cancel,
    ) -> Result<Value, Fault> {
        use psys_outlets::receipt::Outcome;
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
        let body = reply.json();
        // The bill counts even if the answer is a failure or unusable.
        bill(attempt, &body);
        if !(200..300).contains(&reply.status) {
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
        Ok(body)
    }
}
