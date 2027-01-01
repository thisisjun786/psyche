// SPDX-License-Identifier: AGPL-3.0-only
//! The models a person can choose for this conversation, and where they come
//! from: the connection in use first, then every other one that this computer
//! is signed in to. A session whose gateway the person chose keeps to it and
//! only names the others.
use crate::{
    calls::{Calls, Endpoint},
    live::switch::Switch,
    protocol::{Event, GATEWAY, ModelRoute, ModelSource, ModelView, RouteState},
    subscription,
    windows::{self, Windows},
};
use psys_model::{Offered, Provider, Subscription, chatgpt::codex_models};
use psys_outlets::thinking::EFFORTS;
use psys_types::Opening;
use std::{env, sync::Arc};

fn title(provider: Provider) -> String {
    match provider {
        Provider::Codex => subscription::title(provider).into(),
        _ => format!("{} subscription", subscription::title(provider)),
    }
}

/// Labels that say more than the provider's own name.
fn accounts(settings: &Subscription) -> Vec<String> {
    let labels = settings.sign_ins.iter().map(|one| one.account.clone());
    labels
        .filter(|label| label != settings.provider.name())
        .collect()
}

/// What the official client saved for these sign-ins, each name once.
pub(crate) fn saved(settings: &Subscription) -> Option<Vec<Offered>> {
    if !matches!(settings.provider, Provider::ChatGpt | Provider::Codex) {
        return None;
    }
    let usual = subscription::usual(settings.provider);
    let mut found: Vec<Offered> = Vec::new();
    for sign_in in settings.sign_ins.iter().filter(|one| !one.managed) {
        let folder = sign_in.directory.as_ref().or(usual.as_ref());
        for model in folder
            .and_then(|path| codex_models(path))
            .into_iter()
            .flatten()
        {
            if found.iter().all(|known| known.id != model.id) {
                found.push(model);
            }
        }
    }
    Some(found).filter(|found| !found.is_empty())
}

fn known(provider: Provider) -> Vec<Offered> {
    offered(windows::names(provider).collect::<Vec<_>>().as_slice())
}

fn offered(names: &[&str]) -> Vec<Offered> {
    let offered = |id: &&str| Offered {
        id: (*id).into(),
        efforts: None,
    };
    names.iter().map(offered).collect()
}

/// Everything `look` needs once the request has been taken.
pub(crate) struct Look {
    pub switch: Arc<Switch>,
    pub windows: Windows,
    pub now: Opening,
}

impl Look {
    /// An HTTP connection gets one request without any conversation. A
    /// subscription gets none.
    pub async fn look(self, id: u64) -> Event {
        let here = self.switch.now();
        let active = here.provider();
        let mut routes = vec![self.route(&here.calls, true).await];
        // Reading the sign-ins of every client touches many files.
        let found = tokio::task::spawn_blocking(|| {
            let found = subscription::discovered(&subscription::variable).into_iter();
            found
                .map(|settings| (subscription::standing(&settings), settings))
                .collect::<Vec<_>>()
        });
        // Codex and ChatGPT are two ways to use one sign-in.
        let codex = |provider| matches!(provider, Provider::ChatGpt | Provider::Codex);
        let mut shared = active.is_some_and(codex);
        for (standing, settings) in found.await.unwrap_or_default() {
            let provider = settings.provider;
            if active == Some(provider) || (codex(provider) && shared) {
                continue;
            }
            shared |= codex(provider);
            routes.push(if self.switch.pinned() {
                ModelRoute {
                    name: title(provider),
                    provider: None,
                    accounts: Vec::new(),
                    active: false,
                    state: standing.0,
                    resets_ms: standing.1,
                    source: ModelSource::Unlisted,
                    setting: Some(format!("PSYCHE_GATEWAY={}-subscription", provider.name())),
                    models: Vec::new(),
                }
            } else {
                let calls = self.switch.through(Endpoint::Subscription(settings));
                self.route(&calls, false).await
            });
        }
        for service in self.switch.services() {
            if here.name() == service.name() {
                continue;
            }
            let calls = self.switch.through(Endpoint::Service(service.clone()));
            let mut route = self.route(&calls, false).await;
            if self.switch.pinned() {
                route.provider = None;
                route.source = ModelSource::Unlisted;
                route.models.clear();
                route.setting = Some(format!("PSYCHE_GATEWAY={}", service.name()));
            }
            routes.push(route);
        }
        if here.name() != GATEWAY
            && !self.switch.pinned()
            && let Some(address) = self.switch.address()
        {
            routes.push(self.route(address, false).await);
        }
        Event::Models { id, routes }
    }

    async fn route(&self, calls: &Calls, active: bool) -> ModelRoute {
        // Names the person set for this connection work here too.
        let now = active.then(|| self.now.model.clone());
        let settings = match calls.chat_endpoint() {
            Some(Endpoint::Subscription(settings)) => Some(settings),
            _ => None,
        };
        let service = match calls.chat_endpoint() {
            Some(Endpoint::Service(service)) => Some(service),
            _ => None,
        };
        let own = calls.chat_model().map(str::to_owned).or_else(|| {
            let model = env::var("PSYCHE_MODEL").ok()?;
            // The setting can name a model of another provider.
            let makers = windows::makers(&model);
            let fits = match service {
                Some(service) => service.serves(&model) == Some(&*model),
                None => settings.is_none_or(|s| makers.is_some_and(|m| m.contains(&s.provider))),
            };
            fits.then_some(model)
        });
        let first = settings.map(|s| subscription::chat_model(s.provider).0);
        let first = first.or(service.map(|service| service.chat_model()));
        // Any name opens a connection to ask for its list.
        let first = first.unwrap_or(&self.now.model);
        let example = now.clone().or(own.clone());
        let example = example.unwrap_or_else(|| first.into());
        let (offered, source) = match settings {
            Some(settings) => match saved(settings) {
                Some(models) => (models, ModelSource::Listed),
                None => (known(settings.provider), ModelSource::Known),
            },
            None if let Some(service) = service => (offered(service.models()), ModelSource::Known),
            None => {
                let route = if active {
                    Some(self.switch.now())
                } else {
                    self.switch.open(calls.clone(), &example, &self.now).ok()
                };
                let listed = match &route {
                    Some(route) => route.gateway.offered().await,
                    None => None,
                };
                listed.map_or((Vec::new(), ModelSource::Unlisted), |models| {
                    (models, ModelSource::Listed)
                })
            }
        };
        let format = match calls.chat_format() {
            Some(format) => format,
            None if active => self.now.format,
            None => crate::config::model(None).map_or(self.now.format, |c| c.format),
        };
        let plan = calls.plan(format, &example, "", None, self.now.max_output);
        let plan = plan.ok();
        let windows = self.windows.through(calls.chat_endpoint());
        let models = complete([now, own].into_iter().flatten(), offered);
        let models = models.into_iter().map(|model| ModelView {
            window: windows.of(&model.id),
            efforts: EFFORTS
                .into_iter()
                .filter(|level| {
                    let listed = model.efforts.as_ref();
                    listed.is_none_or(|levels| levels.iter().any(|one| one == level))
                        && plan
                            .as_ref()
                            .is_none_or(|plan| plan.suits(&plan.chat, &model.id, level, None))
                })
                .map(str::to_owned)
                .collect(),
            id: model.id,
        });
        let (name, accounts, provider) = match settings {
            Some(s) => (title(s.provider), accounts(s), s.provider.name()),
            None if let Some(service) = service => {
                let name = service.name();
                let title = crate::cloud::title_of(name).unwrap_or(name);
                (title.into(), Vec::new(), name)
            }
            None => {
                let label = match calls.chat_endpoint() {
                    Some(Endpoint::Http(connection)) => Some(connection.account.clone()),
                    _ => env::var("RIYA_ACCOUNT").ok(),
                };
                let label = label.filter(|label| !label.trim().is_empty());
                let name = if label.is_some() {
                    "RIYA"
                } else {
                    "Model gateway"
                };
                (name.into(), label.into_iter().collect(), GATEWAY)
            }
        };
        let (state, resets_ms) = settings.map_or((RouteState::Ready, None), subscription::standing);
        ModelRoute {
            name,
            provider: Some(provider.into()),
            accounts,
            active,
            state,
            resets_ms,
            source,
            setting: None,
            models: models.collect(),
        }
    }
}

/// The offered models, led by any configured one the list leaves out.
fn complete(configured: impl Iterator<Item = String>, offered: Vec<Offered>) -> Vec<Offered> {
    let mut models: Vec<Offered> = Vec::new();
    for id in configured.filter(|id| !id.trim().is_empty()) {
        if [&offered, &models]
            .iter()
            .all(|list| list.iter().all(|m| m.id != id))
        {
            models.push(Offered { id, efforts: None });
        }
    }
    models.extend(offered);
    models
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offered(id: &str) -> Offered {
        Offered {
            id: id.into(),
            efforts: None,
        }
    }

    #[test]
    fn a_configured_model_leads_only_when_the_list_leaves_it_out() {
        let ids = |configured: &[&str], list: &[&str]| -> Vec<String> {
            let list = list.iter().map(|id| offered(id)).collect();
            let models = complete(configured.iter().map(|id| (*id).to_owned()), list);
            models.into_iter().map(|model| model.id).collect()
        };
        assert_eq!(ids(&["b", "b"], &["a", "b"]), ["a", "b"]);
        assert_eq!(ids(&["own", "own"], &["a"]), ["own", "a"]);
        assert_eq!(ids(&["own", ""], &[]), ["own"]);
    }

    #[test]
    fn a_subscription_prefers_what_its_client_saved_and_never_mixes_providers() {
        let folder = tempfile::tempdir().unwrap();
        let settings = |provider| Subscription {
            provider,
            sign_ins: vec![psys_model::SignIn {
                account: "work".into(),
                directory: Some(folder.path().into()),
                managed: false,
            }],
            pin: None,
            order: vec![],
            program: None,
            state: None,
            oauth: None,
            cutoff: Default::default(),
        };
        assert_eq!(saved(&settings(Provider::ChatGpt)), None);
        std::fs::write(
            folder.path().join("models_cache.json"),
            r#"{"models":[{"slug":"plum"}]}"#,
        )
        .unwrap();
        let models = saved(&settings(Provider::ChatGpt)).unwrap();
        assert_eq!(models, [offered("plum")]);
        assert_eq!(saved(&settings(Provider::Claude)), None);
        assert_eq!(accounts(&settings(Provider::Claude)), ["work"]);
        for (provider, part) in [
            (Provider::ChatGpt, "gpt-"),
            (Provider::Grok, "grok-"),
            (Provider::Claude, "claude-"),
            (Provider::Antigravity, "gemini-"),
        ] {
            let names = known(provider);
            // Claude's client also takes its own short names.
            let short = ["opus", "sonnet", "haiku"];
            let own = |m: &Offered| m.id.starts_with(part) || short.contains(&&*m.id);
            assert!(!names.is_empty() && names.iter().all(own), "{part}");
        }
    }
}
