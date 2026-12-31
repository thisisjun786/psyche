// SPDX-License-Identifier: AGPL-3.0-only
//! Grok over HTTP with the product's own sign-in. Requests use the same Chat
//! Completions translation as an API key route, but only a sign-in's
//! short-lived bearer can authorize them.
use super::{Trouble, oauth::GrokSession};
use crate::live::{
    riya::Riya,
    subscription::{
        PAID, SIGN_IN, SignIn, Subscription, fatal,
        slots::{Halt, Slot, Slots},
    },
};
use psys_types::ModelError;
use std::collections::BTreeMap;

pub(in crate::live) struct Direct {
    pub slots: Slots,
    sessions: BTreeMap<String, GrokSession>,
}

impl Direct {
    pub fn open(settings: &Subscription) -> Result<Self, ModelError> {
        let free = |sign_in: &SignIn| {
            let client = settings.oauth.as_ref();
            client.is_some_and(|client| client.stays_free(&sign_in.account))
        };
        if !settings.sign_ins.iter().all(free) {
            return Err(fatal(PAID));
        }
        let slots = Slots::open(settings)?;
        let sessions = settings.sign_ins.iter().map(|sign_in| {
            let session = settings.grok_session(Some(&sign_in.account))?;
            Ok((sign_in.account.clone(), session))
        });
        Ok(Self {
            slots,
            sessions: sessions.collect::<Result<_, ModelError>>()?,
        })
    }

    /// The same sign-ins for one remote conversation.
    pub fn lend(&self, accounts: &[String]) -> Option<Self> {
        Some(Self {
            slots: self.slots.lend(accounts)?,
            sessions: self.sessions.clone(),
        })
    }

    /// Where requests go, and a public name for that route. A reasoning item
    /// can follow the conversation to another account.
    pub fn route(settings: &Subscription) -> Result<(String, Riya), ModelError> {
        let client = settings.oauth.as_ref().ok_or_else(|| fatal(SIGN_IN))?;
        let mut route = Riya::new(client.api(), "grok-direct".into());
        route.grok = true;
        Ok((client.api().to_owned(), route))
    }

    pub fn session(&self, slot: &Slot) -> Result<&GrokSession, Halt> {
        let session = self.sessions.get(&slot.account);
        session.ok_or_else(|| fatal(SIGN_IN).into())
    }

    /// Settle a failure that arrived inside an answer.
    pub fn interrupted(&self, account: &str, trouble: Trouble, model: &str) -> ModelError {
        let halt = match self.slots.find(account) {
            Some(slot) => trouble.stop(slot),
            None => Halt::SignedOut,
        };
        self.slots.interrupted(halt, model)
    }
}

impl Subscription {
    /// This account's own sign-in, for the provider that Psyche reaches itself.
    ///
    /// # Errors
    /// Fails without a registered client or a private folder for the account.
    pub fn grok_session(&self, account: Option<&str>) -> Result<GrokSession, ModelError> {
        let client = self.oauth.clone().ok_or_else(|| fatal(SIGN_IN))?;
        let sign_in = self.find(account).ok_or_else(|| fatal(SIGN_IN))?;
        let folder = sign_in.directory.as_ref().ok_or_else(|| fatal(SIGN_IN))?;
        GrokSession::new(*client, super::super::signing::grok_file(folder))
    }
}
