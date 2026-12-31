// SPDX-License-Identifier: AGPL-3.0-only
//! Send recorded Responses requests straight to the provider.
use super::{
    AuthError, Endpoints,
    account::{Account, Credential, UsageError, identity},
    limits::{Reading, spent},
};
use crate::live::{
    failure::{classify, http_failure, later},
    subscription::{
        Subscription, fatal,
        slots::{Ask, Halt, Report, Seat, Slot, Slots},
    },
    transport::{failed_body, http, interruptible},
};
use psys_outlets::BoxFuture;
use psys_types::{Cancel, HttpFailure, ModelError, Usage};
use reqwest::{
    Client, Response, StatusCode,
    header::{HeaderMap, RETRY_AFTER},
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex, PoisonError};

/// Stands for no account, so nothing recorded under it is ever replayed.
const NOBODY: &str = "0000000000000000";

/// Readdress an encoded request after another account takes over. It returns
/// None when the request already belongs to this account.
fn readdress(bytes: &[u8], tag: &str) -> Result<Option<Vec<u8>>, ModelError> {
    #[derive(serde::Deserialize)]
    struct Key<'a> {
        prompt_cache_key: &'a str,
    }
    let invalid = |_| ModelError::Fatal("Invalid model request".into());
    let key: Key = serde_json::from_slice(bytes).map_err(invalid)?;
    let (shared, owner) = key
        .prompt_cache_key
        .split_once('-')
        .ok_or_else(|| ModelError::Fatal("Invalid model request".into()))?;
    if owner == tag {
        return Ok(None);
    }
    let mut body: Value = serde_json::from_slice(bytes).map_err(invalid)?;
    body["prompt_cache_key"] = json!(format!("{shared}-{tag}"));
    if let Some(input) = body["input"].as_array_mut() {
        input.retain(|item| item["type"] != "reasoning");
    }
    serde_json::to_vec(&body).map(Some).map_err(invalid)
}

pub(in crate::live) struct Direct {
    pub slots: Slots,
    accounts: Vec<Arc<Account>>,
    client: Client,
    url: String,
}

/// A successful reply and the sign-in that gave it.
pub(in crate::live) struct Served {
    pub response: Response,
    pub slot: Arc<Slot>,
    /// Names the account in recorded reasoning.
    pub tag: String,
    /// Names whose allowance it used.
    pub owner: String,
}

/// The sign-in behind an answer in progress.
pub(in crate::live) struct Serving<'a> {
    pub lane: &'a Direct,
    pub slot: Arc<Slot>,
    pub owner: String,
    pub headers: HeaderMap,
}

impl Serving<'_> {
    /// Settle a limit reported inside the answer.
    pub fn stopped(&self, body: &Value, model: &str) -> Option<ModelError> {
        let limit = spent(body, &self.headers, model)?;
        self.slot.report_for(&self.owner, limit);
        Some(self.lane.slots.interrupted(Halt::Exhausted, model))
    }
}

impl Direct {
    pub fn open(settings: &Subscription, endpoints: &Endpoints) -> Result<Self, ModelError> {
        let slots = Slots::open(settings)?;
        let invalid = || fatal("Invalid model configuration");
        let mut accounts: Vec<Arc<Account>> = Vec::new();
        for sign_in in &settings.sign_ins {
            if accounts.iter().any(|a| a.label() == sign_in.account) {
                return Err(invalid());
            }
            let folder = sign_in.directory.clone().ok_or_else(invalid)?;
            let label = sign_in.account.clone();
            let account = if sign_in.managed {
                Account::owned(label, super::file(&folder), endpoints.clone())
            } else {
                Account::linked(label, folder, endpoints.clone())
            };
            accounts.push(account.map_err(|_| invalid())?);
        }
        let url = endpoints.responses();
        Ok(Self {
            slots,
            accounts,
            client: http(&reqwest::Url::parse(&url).map_err(|_| invalid())?)?,
            url,
        })
    }

    /// The same sign-ins and connections for one remote conversation.
    pub fn lend(&self, accounts: &[String]) -> Option<Self> {
        Some(Self {
            slots: self.slots.lend(accounts)?,
            accounts: self.accounts.clone(),
            client: self.client.clone(),
            url: self.url.clone(),
        })
    }

    fn account(&self, slot: &Slot) -> Result<&Arc<Account>, Halt> {
        let found = self.accounts.iter().find(|a| a.label() == slot.account);
        found.ok_or_else(|| fatal("Invalid model configuration").into())
    }

    /// Someone may have signed in to another account since the last request.
    fn identify(&self) {
        for slot in self.slots.iter() {
            if let Ok(Ok(by)) = self.account(slot).map(|account| account.stored()) {
                slot.belongs_to(&by.owner());
            }
        }
    }

    /// The account to encode the next request for. Sending corrects a guess.
    pub fn tag(&self, model: &str) -> String {
        let slot = self.slots.likely(model);
        let account = slot.and_then(|slot| self.account(slot).ok());
        account
            .and_then(|account| Some(account.stored().ok()?.tag()))
            .unwrap_or_else(|| NOBODY.into())
    }

    /// `usage` receives the account asked last and its HTTP error, if any.
    pub async fn send(
        &self,
        body: &[u8],
        model: &str,
        affinity: &str,
        cancel: &Cancel,
        usage: &mut Usage,
        reason: &mut Option<&'static str>,
    ) -> Result<(Served, Seat), ModelError> {
        let request = Sending {
            lane: self,
            body,
            model,
            affinity,
            cancel,
            reason: Mutex::default(),
            failure: Mutex::default(),
        };
        self.identify();
        let served = tokio::select! {
            biased;
            () = cancel.cancelled() => Err(ModelError::Cancelled),
            served = self.slots.serve(model, None, &mut usage.account, &request) => served,
        };
        *reason = request
            .reason
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner);
        if served.is_err() {
            usage.failure = request
                .failure
                .into_inner()
                .unwrap_or_else(PoisonError::into_inner);
        }
        served
    }
}

struct Sending<'a> {
    lane: &'a Direct,
    body: &'a [u8],
    model: &'a str,
    affinity: &'a str,
    cancel: &'a Cancel,
    reason: Mutex<Option<&'static str>>,
    /// The HTTP error of the account asked last.
    failure: Mutex<Option<HttpFailure>>,
}

fn unavailable(slot: &Slot, error: AuthError) -> Halt {
    if error == AuthError::Temporary {
        return later().into();
    }
    slot.report(Report::AuthError);
    Halt::SignedOut
}

enum Step<T> {
    Done(T),
    /// The provider refused the token and did nothing else.
    Refused,
}

impl Sending<'_> {
    fn failed(&self, failure: Option<HttpFailure>) {
        *self.failure.lock().unwrap_or_else(PoisonError::into_inner) = failure;
    }

    async fn read(slot: &Slot, account: &Account, by: &Credential) -> Result<Step<()>, Halt> {
        match account.usage(by, slot.cutoff()).await {
            Ok(reading) => {
                reading.tell(slot, &by.owner());
                Ok(Step::Done(()))
            }
            Err(UsageError::Refused) => Ok(Step::Refused),
            Err(UsageError::Unknown) => Err(later().into()),
        }
    }

    async fn post(&self, slot: &Arc<Slot>, by: &Credential) -> Result<Step<Served>, Halt> {
        let (tag, owner) = (by.tag(), by.owner());
        let body = readdress(self.body, &tag)?.unwrap_or_else(|| self.body.to_vec());
        let mut request = self.lane.client.post(&self.lane.url);
        for (name, value) in identity(by).ok_or_else(|| unavailable(slot, AuthError::Storage))? {
            request = request.header(name, value);
        }
        let request = request
            .header("content-type", "application/json")
            .header("accept", "text/event-stream")
            .header("openai-beta", "responses=experimental")
            .header("session-id", self.affinity)
            .header("thread-id", self.affinity)
            .header("x-client-request-id", self.affinity)
            .body(body);
        let mut reason = None;
        self.failed(None);
        let sent = interruptible(self.cancel, request.send(), &mut reason).await;
        let mut response = match sent {
            Ok(response) => response,
            Err(error) => {
                *self.reason.lock().unwrap_or_else(PoisonError::into_inner) = reason;
                return Err(error.into());
            }
        };
        if let Some(reading) = Reading::headers(response.headers(), self.model) {
            reading.tell(slot, &owner);
        }
        let status = response.status();
        if status.is_success() {
            return Ok(Step::Done(Served {
                response,
                slot: slot.clone(),
                tag,
                owner,
            }));
        }
        let retry = response.headers().get(RETRY_AFTER).cloned();
        let retry = retry.as_ref().and_then(|s| s.to_str().ok());
        // Even if the body breaks off, the status already arrived.
        self.failed(Some(http_failure(status.as_u16(), &Value::Null, retry)));
        if status == StatusCode::UNAUTHORIZED {
            return Ok(Step::Refused);
        }
        let body = failed_body(self.cancel, &mut response, &mut reason).await?;
        self.failed(Some(http_failure(status.as_u16(), &body, retry)));
        if let Some(limit) = spent(&body, response.headers(), self.model) {
            slot.report_for(&owner, limit);
            return Err(Halt::Exhausted);
        }
        let error = classify(status.as_u16(), &body, retry);
        // The workspace or the person lost access. Another account may work.
        let closed = matches!(status, StatusCode::PAYMENT_REQUIRED | StatusCode::FORBIDDEN);
        if closed && matches!(error, ModelError::Fatal(_)) {
            return Err(unavailable(slot, AuthError::Denied));
        }
        Err(error.into())
    }

    async fn reach(&self, slot: &Arc<Slot>) -> Result<Served, Halt> {
        self.failed(None);
        let account = self.lane.account(slot)?;
        // A refused token was not used, so one renewed resend is safe.
        for _ in 0..2 {
            let by = account
                .credential()
                .await
                .map_err(|error| unavailable(slot, error))?;
            // An account with credits would pay for a request on a full plan,
            // so never send while the plan's state is unknown.
            let owner = by.owner();
            slot.belongs_to(&owner);
            if !slot.fresh(&owner) {
                if let Step::Refused = Self::read(slot, account, &by).await? {
                    account.refuse(&by).await;
                    continue;
                }
                // Another sign-in replaced this one meanwhile.
                if !slot.fresh(&owner) {
                    return Err(later().into());
                }
            }
            if slot.limited(self.model).is_some() {
                return Err(Halt::Exhausted);
            }
            match self.post(slot, &by).await? {
                Step::Done(served) => return Ok(served),
                Step::Refused => account.refuse(&by).await,
            }
        }
        Err(unavailable(slot, AuthError::SignInRequired))
    }
}

impl Ask for Sending<'_> {
    type Answer = Served;

    fn measure<'a>(&'a self, slot: &'a Arc<Slot>) -> BoxFuture<'a, ()> {
        Box::pin(async {
            // Asking reports any failure. Here it only leaves the room unread.
            if let Ok(account) = self.lane.account(slot)
                && let Ok(by) = account.credential().await
            {
                let _ = Self::read(slot, account, &by).await;
            }
        })
    }

    fn ask<'a>(&'a self, slot: &'a Arc<Slot>) -> BoxFuture<'a, Result<Served, Halt>> {
        Box::pin(self.reach(slot))
    }
}
