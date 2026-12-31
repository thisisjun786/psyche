// SPDX-License-Identifier: AGPL-3.0-only
//! One signed-in ChatGPT account on this computer.
use super::{
    AuthError, Endpoints, body,
    limits::Reading,
    oauth::{self, Tokens, claims},
    store,
};
use crate::live::subscription::{Cutoff, clock};
use reqwest::{Client, header::HeaderValue};
use sha2::{Digest, Sha256};
use std::{path::PathBuf, sync::Arc};
use tokio::sync::Mutex as Turn;

/// Renew a little early, so a long upload does not outlive its token.
const MARGIN: u64 = 5 * 60;

enum Source {
    Owned(PathBuf),
    /// A Codex folder. Nothing in it is ever written or renewed.
    Linked(PathBuf),
}

#[derive(Default)]
struct State {
    /// A token the provider refused with 401.
    refused: Option<String>,
    /// Renewed tokens the disk did not accept yet, after the refresh token
    /// they replaced.
    unsaved: Option<(String, Tokens)>,
}

/// Share one value per slot across sessions and background work.
/// It has no `Debug`, because it can hold tokens.
pub(super) struct Account {
    label: String,
    source: Source,
    endpoints: Endpoints,
    client: Client,
    now: Arc<dyn Fn() -> u64 + Send + Sync>,
    state: Arc<Turn<State>>,
}

/// Ready to address one request. No `Debug`: it holds the token.
#[derive(Clone)]
pub(super) struct Credential {
    pub token: String,
    pub account: String,
    pub fedramp: bool,
}

impl Credential {
    pub fn bearer(&self) -> Option<HeaderValue> {
        let mut value = HeaderValue::from_str(&format!("Bearer {}", self.token)).ok()?;
        value.set_sensitive(true);
        Some(value)
    }

    /// Names the owner of encrypted reasoning without recording the account.
    pub fn tag(&self) -> String {
        let digest = Sha256::digest(format!("chatgpt\0{}", self.account));
        base16ct::lower::encode_string(&digest[..8])
    }

    /// Names whose allowance this is. Members of one workspace share its
    /// account, but each can have an allowance of their own.
    pub fn owner(&self) -> String {
        let user = claims(&self.token).user.unwrap_or_default();
        let digest = Sha256::digest(format!("owner\0{}\0{user}", self.account));
        base16ct::lower::encode_string(&digest[..8])
    }
}

impl From<Tokens> for Credential {
    fn from(tokens: Tokens) -> Self {
        Self {
            token: tokens.access,
            account: tokens.account,
            fedramp: tokens.fedramp,
        }
    }
}

impl Account {
    /// Use a slot file written by a finished [`super::Login`].
    pub fn owned(
        label: String,
        file: PathBuf,
        endpoints: Endpoints,
    ) -> Result<Arc<Self>, AuthError> {
        Self::open(label, Source::Owned(file), endpoints)
    }

    /// Follow the official client's sign-in in its `CODEX_HOME`, read-only.
    pub fn linked(
        label: String,
        codex_home: PathBuf,
        endpoints: Endpoints,
    ) -> Result<Arc<Self>, AuthError> {
        Self::open(label, Source::Linked(codex_home), endpoints)
    }

    fn open(label: String, source: Source, endpoints: Endpoints) -> Result<Arc<Self>, AuthError> {
        Ok(Arc::new(Self {
            label,
            source,
            client: endpoints.client(&endpoints.api)?,
            endpoints,
            now: Arc::new(clock::now),
            state: Arc::default(),
        }))
    }

    #[cfg(test)]
    pub(super) fn at(self: Arc<Self>, now: impl Fn() -> u64 + Send + Sync + 'static) -> Arc<Self> {
        let mut account = Arc::into_inner(self).expect("an account that is not shared yet");
        account.now = Arc::new(now);
        Arc::new(account)
    }

    /// The public slot name used in receipts.
    #[must_use]
    pub fn label(&self) -> &str {
        &self.label
    }

    fn seconds(&self) -> u64 {
        (self.now)() / 1000
    }

    /// The signed-in account as it is on disk. Sends nothing.
    pub(super) fn stored(&self) -> Result<Credential, AuthError> {
        let tokens = match &self.source {
            Source::Owned(file) => store::read(file)?,
            Source::Linked(home) => store::linked(home)?,
        };
        Ok(tokens.into())
    }

    fn valid(&self, tokens: &Tokens, margin: u64) -> bool {
        claims(&tokens.access)
            .expires
            .is_none_or(|at| at > self.seconds() + margin)
    }

    /// Read the current sign-in and renew an owned one when it is due.
    pub(super) async fn credential(self: &Arc<Self>) -> Result<Credential, AuthError> {
        let mut state = self.state.clone().lock_owned().await;
        let file = match &self.source {
            Source::Linked(home) => {
                let tokens = store::linked(home)?;
                if state.refused.as_ref() == Some(&tokens.access) || !self.valid(&tokens, 0) {
                    return Err(AuthError::LinkedExpired);
                }
                return Ok(tokens.into());
            }
            Source::Owned(file) => file.clone(),
        };
        if state.unsaved.is_none() {
            let tokens = store::read(&file)?;
            if state.refused.as_ref() != Some(&tokens.access) && self.valid(&tokens, MARGIN) {
                return Ok(tokens.into());
            }
        }
        // Renewal spends the old token. Finish and store it even if the
        // request that needed it is cancelled.
        let account = self.clone();
        tokio::spawn(async move { account.renew(&mut state, &file).await })
            .await
            .map_err(|_| AuthError::Temporary)?
            .map(Credential::from)
    }

    async fn renew(&self, state: &mut State, file: &std::path::Path) -> Result<Tokens, AuthError> {
        let _lock = store::lock(file).await?;
        // Another process may have renewed, replaced or removed the sign-in.
        let stored = store::read(file)?;
        let on_disk = stored.refresh.clone();
        let current = match &state.unsaved {
            Some((spent, tokens)) if *spent == on_disk => tokens.clone(),
            _ => stored,
        };
        let usable =
            state.refused.as_ref() != Some(&current.access) && self.valid(&current, MARGIN);
        let tokens = if usable {
            current
        } else {
            let fresh = oauth::refresh(&self.client, &self.endpoints, &current).await?;
            // A sign-out during the request must stay signed out.
            if !file.exists() {
                return Err(AuthError::SignInRequired);
            }
            fresh
        };
        // The old token is spent, so keep the new one until a write succeeds.
        state.unsaved = match store::write(file, &tokens) {
            Ok(()) => None,
            Err(_) => Some((on_disk, tokens.clone())),
        };
        Ok(tokens)
    }

    /// Note a 401. The next [`Self::credential`] call renews or rereads the
    /// sign-in.
    pub async fn refuse(&self, credential: &Credential) {
        self.state.lock().await.refused = Some(credential.token.clone());
    }

    /// Ask what is left of the plan. This uses none of it.
    pub async fn usage(
        &self,
        credential: &Credential,
        cutoff: Cutoff,
    ) -> Result<Reading, UsageError> {
        let mut request = self
            .client
            .get(self.endpoints.usage())
            .header("accept", "application/json");
        for (name, value) in identity(credential).ok_or(UsageError::Unknown)? {
            request = request.header(name, value);
        }
        let response = request.send().await.map_err(|_| UsageError::Unknown)?;
        if response.status() == reqwest::StatusCode::UNAUTHORIZED {
            return Err(UsageError::Refused);
        }
        if !response.status().is_success() {
            return Err(UsageError::Unknown);
        }
        body(response)
            .await
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .and_then(|value| Reading::usage(&value, cutoff))
            .ok_or(UsageError::Unknown)
    }
}

pub(super) enum UsageError {
    /// The token was not accepted.
    Refused,
    Unknown,
}

/// Name the account and Psyche. Never claim to be another client.
pub(super) fn identity(credential: &Credential) -> Option<Vec<(&'static str, HeaderValue)>> {
    let mut headers = vec![
        ("authorization", credential.bearer()?),
        (
            "chatgpt-account-id",
            HeaderValue::from_str(&credential.account).ok()?,
        ),
        ("originator", HeaderValue::from_static(super::ORIGINATOR)),
        ("user-agent", HeaderValue::from_static(super::USER_AGENT)),
    ];
    if credential.fedramp {
        headers.push(("x-openai-fedramp", HeaderValue::from_static("true")));
    }
    Some(headers)
}
