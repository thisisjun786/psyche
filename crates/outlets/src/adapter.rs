// SPDX-License-Identifier: AGPL-3.0-only
//! What a product can learn about its model connections, and what it can ask.
//!
//! An [`Adapter`] reports accounts and models. The product decides which model
//! does which job and how much of this a person sees. No type here can hold a
//! key, a token, a folder or a readable address, so a host may show, log or
//! serialize every value.
use crate::{
    BoxFuture, Cancel,
    capability::{Capability, Change, Lane, Reason, RouteKey, RouteKind},
};
use serde::{Deserialize, Serialize};
use std::fmt;

/// Reading sends nothing to a provider. Only [`Adapter::check`] and
/// [`Adapter::reprobe`] send requests, once per call and never by themselves.
pub trait Adapter: Send + Sync {
    /// Every account, with what is already known. This opens no keychain.
    fn accounts(&self) -> Vec<Account>;

    /// Look at the credential of one account again. This may open the system
    /// keychain and then wait until a person unlocks it, so call it only on
    /// request and away from an async thread. It sends nothing.
    ///
    /// # Errors
    /// Fails if there is no such account.
    fn check_account(&self, id: &AccountId) -> Result<Account, AdapterError>;

    /// Every registered model of all lanes.
    ///
    /// # Errors
    /// Fails if the stored results cannot be read.
    fn models(&self) -> Result<Models, AdapterError>;

    /// Send one small request to see whether the connection answers. It may be
    /// billed like any other request. It changes no stored result.
    ///
    /// # Errors
    /// Fails if the model has no connection or the check is cancelled. A
    /// provider that does not answer is a [`Health`], not an error.
    fn check<'a>(
        &'a self,
        id: &'a ModelId,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Health, AdapterError>>;

    /// Run one probe because the host or a person asked for it. It sends one
    /// trial per option and replaces what was known.
    ///
    /// # Errors
    /// Fails if the model has no connection, the result cannot be stored or
    /// the probe is cancelled.
    fn reprobe<'a>(
        &'a self,
        id: &'a ModelId,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<ModelEntry, AdapterError>>;
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug, Serialize, Deserialize)]
pub struct AccountId {
    /// A public name.
    pub provider: String,
    /// The label that the host gave this account.
    pub account: String,
}

/// One account of a provider.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Account {
    pub id: AccountId,
    pub access: Access,
    pub state: State,
    /// The used fraction of its fullest allowance at the last report.
    pub used: Option<f64>,
    /// Limits that are reached now.
    pub limits: Vec<Limit>,
}

/// How an account proves who it is.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Access {
    /// A server on this computer that asks for nothing.
    Open,
    /// A key that the host holds itself.
    Key,
    KeyFile,
    Keychain,
    /// A subscription sign-in.
    SignIn,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum State {
    /// The key can be read, or the sign-in reported its allowance. A provider
    /// can still refuse it.
    Ready,
    /// Nothing is known yet.
    NotChecked,
    /// There is no key under this name.
    Missing,
    /// The keychain did not release the key.
    Locked,
    /// No keychain answered.
    Unavailable,
    /// What was found is not a key.
    Unusable,
    /// A person has to sign in, for the first time or again.
    SignInNeeded,
}

/// A reached allowance.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Limit {
    /// The part of the model names it covers. `None` covers every model.
    pub family: Option<String>,
    /// Milliseconds since 1970.
    pub resets_at: u64,
}

/// Names one registration. It stays the same when the route changes.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug, Serialize, Deserialize)]
pub struct ModelId {
    pub lane: Lane,
    /// The model's name at the provider.
    pub model: String,
    /// The host's public name for this registration.
    pub name: String,
    pub route_kind: RouteKind,
}

#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub struct Models {
    /// In the order of the lanes.
    pub models: Vec<ModelEntry>,
    /// Stored results that cannot be read and belong to no connected model.
    pub unreadable: usize,
}

/// A registered model and what its probe proved.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct ModelEntry {
    pub id: ModelId,
    /// The provider's public name, if the host connected the model.
    pub provider: Option<String>,
    /// How it is reached now. It names an address only by its digest.
    pub route: RouteKey,
    /// Whether this host can check or probe it.
    pub connected: bool,
    pub probe: Probe,
    /// What a request may ask for. Every one of these was proven.
    pub options: Vec<Capability>,
    /// What was asked about but may not be used.
    pub withheld: Vec<Withheld>,
}

#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Probe {
    /// No probe has started.
    Never,
    /// The stored result cannot be read. A new probe replaces it.
    Damaged,
    Current,
    /// The route differs from the probed one. The options still apply until
    /// someone asks for a new probe.
    Stale(Vec<Change>),
}

#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Withheld {
    pub option: Capability,
    pub reason: Reason,
}

/// What one small request showed about a connection.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Health {
    /// The model answered. Whether the answer was right is for a probe to say.
    Answering,
    /// The route or provider refused the request.
    Refused,
    /// A limit, an outage, a refused account or a broken answer.
    NoAnswer,
}

/// The texts are fixed, so they repeat no name, path or provider reply.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AdapterError {
    /// A name, an option or a reference cannot be used, or is used twice.
    Invalid,
    /// A name contains the key of its connection.
    Secret,
    /// There is no such account or connected model.
    Unknown,
    /// None of the model's options has a trial.
    NoTrial,
    Cancelled,
    /// The stored results cannot be read or written.
    Storage,
}

impl fmt::Display for AdapterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Invalid => "The connection has an invalid or repeated setting",
            Self::Secret => "A public name must not contain the key",
            Self::Unknown => "There is no such account or connected model",
            Self::NoTrial => "None of the model's options can be tried",
            Self::Cancelled => "The request was cancelled",
            Self::Storage => "The stored results are unavailable",
        })
    }
}
impl std::error::Error for AdapterError {}
