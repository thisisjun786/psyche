// SPDX-License-Identifier: AGPL-3.0-only
//! RIYA's side of the [`Adapter`]: accounts and probed models as a host set
//! them up. It chooses no model and knows nothing about what one is for.
use crate::{
    Subscription,
    capability::{Registration, Registry, RegistryError, trial},
    keychain::{Entry, KeychainError},
    lanes::secret,
    live::is_reference,
};
pub use psyche_outlets::adapter::{
    Access, Account, AccountId, Adapter, AdapterError, Health, Limit, ModelEntry, ModelId, Models,
    Probe, State, Withheld,
};
use psyche_outlets::{
    BoxFuture, Cancel,
    capability::{Capability, Reason, Record, RouteKey, Subject, Trouble, public_name},
};
use std::{
    path::Path,
    sync::{Arc, Mutex, PoisonError},
};

/// The accounts and models that a host connected. It has no `Debug`, because
/// it can hold a key.
#[derive(Default)]
pub struct RiyaAdapter {
    registry: Option<Registry>,
    keys: Vec<KeyAccount>,
    subscriptions: Vec<Subscription>,
    models: Vec<Connected>,
}

struct KeyAccount {
    id: AccountId,
    /// Shown in place of a name that turned out to contain the key.
    hidden: String,
    source: Source,
}

enum Source {
    Open,
    Key(String),
    /// The whole `RIYA_FILE:` reference.
    File(String),
    /// With the reason why the last look found no key.
    Keychain(Entry, Mutex<Option<KeychainError>>),
}

struct Connected {
    provider: String,
    registration: Registration,
    subject: Arc<dyn Subject>,
}

impl RiyaAdapter {
    /// Without a registry it reports accounts only.
    #[must_use]
    pub fn new(registry: Option<Registry>) -> Self {
        Self {
            registry,
            ..Self::default()
        }
    }

    /// Add an account that uses a key. `key` takes the same forms as
    /// [`Settings::key`](crate::lanes::Settings::key). This reads nothing.
    ///
    /// # Errors
    /// Fails if a name is not public or already used, or the reference cannot
    /// name an entry.
    pub fn add_key(
        &mut self,
        provider: &str,
        account: &str,
        key: Option<&str>,
    ) -> Result<(), AdapterError> {
        if !public_name(provider) || !public_name(account) {
            return Err(AdapterError::Invalid);
        }
        let source = match key {
            None => Source::Open,
            Some(key) => match Entry::from_reference(key) {
                Some(entry) => {
                    Source::Keychain(entry.map_err(|_| AdapterError::Invalid)?, Mutex::default())
                }
                None if is_reference(key) => Source::File(key.into()),
                None => Source::Key(key.into()),
            },
        };
        let id = AccountId {
            provider: provider.into(),
            account: account.into(),
        };
        self.free(&id)?;
        let hidden = format!("[hidden {}]", self.keys.len() + 1);
        self.keys.push(KeyAccount { id, hidden, source });
        Ok(())
    }

    /// Add the sign-ins of one subscription, in the order the host chose.
    ///
    /// # Errors
    /// Fails if a label is empty, not printable or already used.
    pub fn add_subscription(&mut self, settings: Subscription) -> Result<(), AdapterError> {
        let mut seen = Vec::new();
        for sign_in in &settings.sign_ins {
            let id = AccountId {
                provider: settings.provider.name().into(),
                account: sign_in.account.clone(),
            };
            let empty = id.account.trim().is_empty();
            if empty || id.account.contains(char::is_control) || seen.contains(&id) {
                return Err(AdapterError::Invalid);
            }
            self.free(&id)?;
            seen.push(id);
        }
        self.subscriptions.push(settings);
        Ok(())
    }

    /// Connect a model. `subject` is the open connection that requests use.
    /// The same registration replaces its earlier connection, for example
    /// after its client was updated. This sends nothing. Register the model
    /// with [`Registry::register`], which runs the first probe.
    ///
    /// # Errors
    /// Fails without a registry, if the registration is invalid or if a name
    /// contains the connection's key.
    pub fn connect(
        &mut self,
        provider: &str,
        registration: Registration,
        subject: Arc<dyn Subject>,
    ) -> Result<(), AdapterError> {
        if self.registry.is_none() || !public_name(provider) {
            return Err(AdapterError::Invalid);
        }
        registration.check(&*subject).map_err(failed)?;
        let route = &registration.route;
        let shown = [
            Some(provider),
            Some(&route.provider_or_endpoint),
            route.client_version.as_deref(),
        ];
        if shown
            .into_iter()
            .flatten()
            .any(|text| subject.reveals(text))
        {
            return Err(AdapterError::Secret);
        }
        let connected = Connected {
            provider: provider.into(),
            registration,
            subject,
        };
        let id = connected.id();
        self.models.retain(|known| known.id() != id);
        self.models.push(connected);
        Ok(())
    }

    fn free(&self, id: &AccountId) -> Result<(), AdapterError> {
        let keys = self.keys.iter().map(|key| &key.id);
        let used = keys.into_iter().any(|known| known == id)
            || self.subscriptions.iter().any(|settings| {
                settings.provider.name() == id.provider
                    && settings.sign_ins.iter().any(|s| s.account == id.account)
            });
        (!used).then_some(()).ok_or(AdapterError::Invalid)
    }

    fn find(&self, id: &ModelId) -> Result<(&Registry, &Connected), AdapterError> {
        let connected = self.models.iter().find(|model| model.id() == *id);
        self.registry
            .as_ref()
            .zip(connected)
            .ok_or(AdapterError::Unknown)
    }
}

impl KeyAccount {
    fn account(&self) -> Account {
        let (access, state, key) = match &self.source {
            Source::Open => (Access::Open, State::Ready, None),
            Source::Key(key) => {
                let state = secret(key).map_or(State::Unusable, |_| State::Ready);
                (Access::Key, state, Some(key.clone()))
            }
            Source::File(reference) => {
                let key = secret(reference).ok();
                let path = reference.split_once(':').map_or("", |(_, path)| path);
                let state = match key {
                    Some(_) => State::Ready,
                    None if Path::new(path).exists() => State::Unusable,
                    None => State::Missing,
                };
                (Access::KeyFile, state, key)
            }
            Source::Keychain(entry, last) => {
                let key = entry.known();
                let last = *last.lock().unwrap_or_else(PoisonError::into_inner);
                (Access::Keychain, keychain_state(key.is_some(), last), key)
            }
        };
        let public = |text: &str| match &key {
            Some(key) if !key.is_empty() && text.contains(key.as_str()) => self.hidden.clone(),
            _ => text.to_owned(),
        };
        Account {
            id: AccountId {
                provider: public(&self.id.provider),
                account: public(&self.id.account),
            },
            access,
            state,
            used: None,
            limits: vec![],
        }
    }
}

fn keychain_state(read: bool, last: Option<KeychainError>) -> State {
    match last {
        _ if read => State::Ready,
        None => State::NotChecked,
        Some(KeychainError::Missing) => State::Missing,
        Some(KeychainError::Denied) => State::Locked,
        Some(KeychainError::Unavailable) => State::Unavailable,
        Some(KeychainError::Name | KeychainError::Key) => State::Unusable,
    }
}

fn sign_ins(settings: &Subscription) -> impl Iterator<Item = Account> + '_ {
    settings.standings().into_iter().map(|standing| Account {
        state: if standing.needs_sign_in {
            State::SignInNeeded
        } else if standing.used.is_some() || !standing.limits.is_empty() {
            State::Ready
        } else {
            State::NotChecked
        },
        id: AccountId {
            provider: settings.provider.name().into(),
            account: standing.account,
        },
        access: Access::SignIn,
        used: standing.used,
        limits: standing
            .limits
            .into_iter()
            .map(|(family, resets_at)| Limit {
                family: (!family.is_empty()).then_some(family),
                resets_at,
            })
            .collect(),
    })
}

impl Connected {
    fn id(&self) -> ModelId {
        identify(&self.registration.name, &self.registration.route)
    }

    fn entry(
        &self,
        found: Result<Option<Record>, RegistryError>,
    ) -> Result<ModelEntry, AdapterError> {
        let blank = |probe| ModelEntry {
            id: self.id(),
            provider: None,
            route: self.registration.route.clone(),
            connected: true,
            probe,
            options: vec![],
            withheld: vec![],
        };
        let mut entry = match found {
            Ok(Some(record)) => recorded(&record),
            Ok(None) => blank(Probe::Never),
            Err(RegistryError::Damaged) => blank(Probe::Damaged),
            Err(error) => return Err(failed(error)),
        };
        entry.provider = Some(self.provider.clone());
        entry.connected = true;
        // The host may ask for options that no probe has tried yet.
        let base = self.registration.route.lane.base();
        for option in base.iter().chain(&self.registration.options) {
            let withheld = entry.withheld.iter().map(|known| &known.option);
            if !entry.options.iter().chain(withheld).any(|o| o == option) {
                entry.withheld.push(Withheld {
                    option: option.clone(),
                    reason: Reason::Unverified,
                });
            }
        }
        Ok(entry)
    }

    /// What to ask in a health check. A proven option comes first, because a
    /// failed one would make a working connection look broken.
    fn question(&self, record: Option<&Record>) -> Option<psyche_outlets::capability::Trial> {
        let route = &self.registration.route;
        let known = record.map_or(&[][..], |record| &record.options);
        let proven = known
            .iter()
            .map(|tried| &tried.option)
            .filter(|option| record.is_some_and(|record| record.offers(option).is_ok()));
        let base = route.lane.base();
        let mut options = base.iter().chain(proven).chain(&self.registration.options);
        options.find_map(|option: &Capability| trial(option, &route.model_id))
    }
}

fn identify(name: &str, route: &RouteKey) -> ModelId {
    ModelId {
        lane: route.lane,
        model: route.model_id.clone(),
        name: name.into(),
        route_kind: route.route_kind,
    }
}

/// The view of a record that no connection of this host belongs to.
fn recorded(record: &Record) -> ModelEntry {
    let (mut options, mut withheld) = (vec![], vec![]);
    for tried in &record.options {
        let option = tried.option.clone();
        match record.offers(&option) {
            Ok(()) => options.push(option),
            Err(reason) => withheld.push(Withheld { option, reason }),
        }
    }
    let changes = record.stale();
    ModelEntry {
        id: identify(&record.name, &record.current.route),
        provider: None,
        route: record.current.route.clone(),
        connected: false,
        probe: if changes.is_empty() {
            Probe::Current
        } else {
            Probe::Stale(changes)
        },
        options,
        withheld,
    }
}

fn failed(error: RegistryError) -> AdapterError {
    match error {
        RegistryError::Route(_) | RegistryError::Lane(_) => AdapterError::Invalid,
        RegistryError::Secret => AdapterError::Secret,
        RegistryError::Unregistered => AdapterError::Unknown,
        RegistryError::Cancelled => AdapterError::Cancelled,
        RegistryError::Damaged | RegistryError::Io(_) => AdapterError::Storage,
    }
}

impl Adapter for RiyaAdapter {
    fn accounts(&self) -> Vec<Account> {
        let keys = self.keys.iter().map(KeyAccount::account);
        keys.chain(self.subscriptions.iter().flat_map(sign_ins))
            .collect()
    }

    fn check_account(&self, id: &AccountId) -> Result<Account, AdapterError> {
        // A caller knows a hidden name only as it was shown.
        let named = |key: &&KeyAccount| key.id == *id || key.account().id == *id;
        if let Some(key) = self.keys.iter().find(named) {
            if let Source::Keychain(entry, last) = &key.source {
                let found = entry.key().err();
                *last.lock().unwrap_or_else(PoisonError::into_inner) = found;
            }
            return Ok(key.account());
        }
        let mut accounts = self.subscriptions.iter().flat_map(sign_ins);
        accounts
            .find(|account| account.id == *id)
            .ok_or(AdapterError::Unknown)
    }

    fn models(&self) -> Result<Models, AdapterError> {
        let Some(registry) = &self.registry else {
            return Ok(Models::default());
        };
        let known: Vec<_> = self.models.iter().map(|m| &m.registration).collect();
        let (others, unreadable) = registry.others(&known).map_err(failed)?;
        let mut models = self
            .models
            .iter()
            .map(|model| model.entry(registry.peek(&model.registration)))
            .collect::<Result<Vec<_>, _>>()?;
        models.extend(others.iter().map(recorded));
        models.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(Models { models, unreadable })
    }

    fn check<'a>(
        &'a self,
        id: &'a ModelId,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Health, AdapterError>> {
        Box::pin(async move {
            let (registry, model) = self.find(id)?;
            // A record that cannot be read says nothing about the connection.
            let record = registry.peek(&model.registration).ok().flatten();
            let trial = model.question(record.as_ref());
            let trial = trial.ok_or(AdapterError::NoTrial)?;
            if cancel.is_cancelled() {
                return Err(AdapterError::Cancelled);
            }
            match model.subject.ask(&trial, cancel).await {
                Ok(_) => Ok(Health::Answering),
                Err(Trouble::Refused) => Ok(Health::Refused),
                Err(Trouble::Inconclusive) => Ok(Health::NoAnswer),
                Err(Trouble::Cancelled) => Err(AdapterError::Cancelled),
            }
        })
    }

    fn reprobe<'a>(
        &'a self,
        id: &'a ModelId,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<ModelEntry, AdapterError>> {
        Box::pin(async move {
            let (registry, model) = self.find(id)?;
            let (registration, subject) = (&model.registration, &*model.subject);
            let record = match registry.reprobe(registration, subject, cancel).await {
                // The person asked before the host registered the model.
                Err(RegistryError::Unregistered) => {
                    registry.register(registration, subject, cancel).await
                }
                record => record,
            };
            model.entry(record.map(Some))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_keychain_account_says_why_it_has_no_key() {
        for (last, state) in [
            (None, State::NotChecked),
            (Some(KeychainError::Missing), State::Missing),
            (Some(KeychainError::Denied), State::Locked),
            (Some(KeychainError::Unavailable), State::Unavailable),
            (Some(KeychainError::Key), State::Unusable),
        ] {
            assert_eq!(keychain_state(false, last), state);
            assert_eq!(keychain_state(true, last), State::Ready);
        }
    }
}
