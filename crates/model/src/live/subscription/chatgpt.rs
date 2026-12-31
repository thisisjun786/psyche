// SPDX-License-Identifier: AGPL-3.0-only
//! ChatGPT subscription access over direct HTTP.
//!
//! Sign-in follows the public flow of the official Codex client. Requests name
//! Psyche as their origin. No API key is ever read here, so a used-up
//! subscription cannot turn into metered API billing.
mod account;
mod callback;
pub(super) mod direct;
mod limits;
mod oauth;
mod store;
#[cfg(test)]
mod tests;

pub(in crate::live) use direct::{Direct, Serving};
pub use oauth::{BrowserLogin, DeviceLogin, Login};

use reqwest::Url;
use std::{
    fmt,
    path::{Path, PathBuf},
};

/// Psyche's own sign-in inside a slot's folder.
pub(super) fn file(folder: &Path) -> PathBuf {
    folder.join("chatgpt.json")
}

/// Names the account signed in at this folder without revealing it.
pub(super) fn owner(folder: &Path, managed: bool) -> Option<String> {
    let tokens = if managed {
        store::read(&file(folder))
    } else {
        store::linked(folder)
    };
    tokens.ok().map(|t| account::Credential::from(t).owner())
}

/// Whether a Codex folder holds a ChatGPT sign-in. Codex keeps an API key in
/// the same file, and Psyche never uses that. This sends nothing.
#[must_use]
pub fn codex_signed_in(folder: &Path) -> bool {
    !matches!(store::linked(folder), Err(AuthError::NotSubscription))
}

/// Remove a sign-in file once no process is renewing it. A renewal that waits
/// for the lock then finds no sign-in. Returns whether there was one.
pub(super) async fn remove(file: &Path) -> Result<bool, AuthError> {
    if std::fs::symlink_metadata(file).is_err() {
        return Ok(false);
    }
    let _lock = store::lock(file).await?;
    store::remove(file)
}

pub(super) fn login(folder: &Path) -> Result<Login, AuthError> {
    Login::new(Endpoints::default(), file(folder))
}

/// The public client registered for Codex sign-in. It is not a secret.
const CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
const ORIGINATOR: &str = "psyche";
const USER_AGENT: &str = concat!("psyche/", env!("CARGO_PKG_VERSION"));

/// Fixed text only. Provider replies can echo credentials, so none of their
/// text is kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthError {
    /// The slot has no usable sign-in. Only the user can fix this.
    SignInRequired,
    /// The linked Codex sign-in has lapsed. Codex itself must renew it.
    LinkedExpired,
    /// The Codex folder does not hold a ChatGPT sign-in, or holds an API key.
    NotSubscription,
    /// This account is not one that Psyche signs in.
    NotManaged,
    /// The user or provider declined the sign-in.
    Denied,
    /// The user did not finish in time.
    TimedOut,
    /// This server does not offer device codes. Use the browser.
    DeviceCodeUnavailable,
    /// Both registered callback ports are in use.
    PortsBusy,
    /// The sign-in service could not be reached or gave an unusable answer.
    Temporary,
    /// The slot file is missing permissions, damaged or not private.
    Storage,
}

impl fmt::Display for AuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::SignInRequired => "Sign in to this ChatGPT account again",
            Self::LinkedExpired => "Open Codex once to renew the linked ChatGPT sign-in",
            Self::NotSubscription => "The Codex folder has no ChatGPT subscription sign-in",
            Self::NotManaged => "This sign-in belongs to Codex. Use codex login",
            Self::Denied => "ChatGPT sign-in was declined",
            Self::TimedOut => "ChatGPT sign-in timed out",
            Self::DeviceCodeUnavailable => "Device codes are unavailable. Sign in with a browser",
            Self::PortsBusy => "Another sign-in is using ports 1455 and 1457",
            Self::Temporary => "ChatGPT sign-in service is unavailable",
            Self::Storage => "The ChatGPT sign-in file is unusable or not private",
        })
    }
}

impl std::error::Error for AuthError {}

/// Where to sign in and send requests. Only tests need other values.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::live) struct Endpoints {
    issuer: String,
    api: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            issuer: "https://auth.openai.com".into(),
            api: "https://chatgpt.com/backend-api".into(),
        }
    }
}

impl Endpoints {
    fn responses(&self) -> String {
        format!("{}/codex/responses", self.api)
    }

    fn usage(&self) -> String {
        format!("{}/wham/usage", self.api)
    }

    fn client(&self, root: &str) -> Result<reqwest::Client, AuthError> {
        let url = Url::parse(root).map_err(|_| AuthError::Temporary)?;
        crate::live::http_client(&url)
            .ok_or(AuthError::Temporary)?
            .user_agent(USER_AGENT)
            .connect_timeout(std::time::Duration::from_secs(10))
            .timeout(std::time::Duration::from_secs(45))
            .build()
            .map_err(|_| AuthError::Temporary)
    }
}

/// Read a bounded reply. The body never reaches an error or a log.
async fn body(mut response: reqwest::Response) -> Result<Vec<u8>, AuthError> {
    const MAX: usize = 256 * 1024;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| AuthError::Temporary)? {
        if bytes.len() + chunk.len() > MAX {
            return Err(AuthError::Temporary);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}
