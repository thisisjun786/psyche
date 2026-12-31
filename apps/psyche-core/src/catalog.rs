// SPDX-License-Identifier: AGPL-3.0-only
//! The models a person can choose for this conversation, and where they come
//! from. A change of model keeps the connection, so only the connection in use
//! lists its models. Other sign-ins are named, never offered as if they worked.
use crate::{
    calls::{Calls, Endpoint},
    protocol::{Event, ModelRoute, ModelSource, ModelView},
    subscription,
    windows::{self, Windows},
};
use psys_model::{Gateway, Offered, Provider, Subscription, chatgpt::codex_models};
use psys_outlets::thinking::EFFORTS;
use psys_types::Opening;
use std::{env, path::PathBuf, sync::Arc};

/// What answers the conversation.
enum Route {
    Subscription(Subscription),
    /// A key at an address. The label is public, the address is not shown.
    Http(Option<String>),
}

impl Route {
    fn find(chat: Option<Endpoint>) -> Self {
        let label = |name: String| Some(name).filter(|name| !name.trim().is_empty());
        match chat {
            Some(Endpoint::Subscription(subscription)) => Self::Subscription(subscription),
            Some(Endpoint::Http(connection)) => Self::Http(label(connection.account)),
            None => {
                let provider = subscription::selected(|name| env::var(name).ok());
                let settings = provider.ok().flatten().and_then(|provider| {
                    subscription::settings(provider, subscription::variable).ok()
                });
                match settings {
                    Some(settings) => Self::Subscription(settings),
                    None => Self::Http(env::var("RIYA_ACCOUNT").ok().and_then(label)),
                }
            }
        }
    }
}

fn title(provider: Provider) -> &'static str {
    match provider {
        Provider::Claude => "Claude subscription",
        Provider::ChatGpt => "ChatGPT subscription",
        Provider::Codex => "ChatGPT through Codex",
        Provider::Grok | Provider::GrokDirect => "Grok subscription",
        Provider::Antigravity => "Antigravity subscription",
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
fn saved(settings: &Subscription, usual: Option<PathBuf>) -> Option<Vec<Offered>> {
    if !matches!(settings.provider, Provider::ChatGpt | Provider::Codex) {
        return None;
    }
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
    let names = windows::names(provider);
    let offered = |id: &str| Offered {
        id: id.into(),
        efforts: None,
    };
    names.map(offered).collect()
}

/// Everything `look` needs once the request has been taken.
pub(crate) struct Look {
    pub gateway: Arc<Gateway>,
    pub windows: Windows,
    pub now: Opening,
}

impl Look {
    /// Ask the connection in use for its models. An HTTP connection gets one
    /// request without any conversation. A subscription gets none.
    pub async fn look(self, id: u64) -> Event {
        let Self {
            gateway,
            windows,
            now,
        } = self;
        let calls = Calls::from_env().unwrap_or_default();
        let plan = calls.plan(now.format, &now.model, "", None, now.max_output);
        let plan = plan.ok();
        let route = Route::find(plan.as_ref().and_then(|plan| plan.chat.clone()));
        let (offered, source) = match &route {
            Route::Http(_) => match gateway.offered().await {
                Some(models) => (models, ModelSource::Listed),
                None => (Vec::new(), ModelSource::Unlisted),
            },
            Route::Subscription(settings) => {
                match saved(settings, subscription::usual(settings.provider)) {
                    Some(models) => (models, ModelSource::Listed),
                    None => (known(settings.provider), ModelSource::Known),
                }
            }
        };
        // Names the person set for this connection work here too.
        let chosen = calls.chat_model().map(str::to_owned);
        let chosen = chosen.or_else(|| env::var("PSYCHE_MODEL").ok());
        let configured = [Some(now.model.clone()), chosen];
        let models = complete(configured.into_iter().flatten(), offered);
        let models = models.into_iter().map(|model| ModelView {
            window: windows.of(&model.id),
            efforts: EFFORTS
                .into_iter()
                .filter(|level| {
                    let listed = model.efforts.as_ref();
                    listed.is_none_or(|levels| levels.iter().any(|one| one == level))
                        && plan
                            .as_ref()
                            .is_none_or(|plan| plan.takes(&plan.chat, &model.id, level, None))
                })
                .map(str::to_owned)
                .collect(),
            id: model.id,
        });
        let (name, accounts, active) = match &route {
            Route::Http(label) => {
                let name = if label.is_some() {
                    "RIYA"
                } else {
                    "Model gateway"
                };
                (name, label.iter().cloned().collect(), None)
            }
            Route::Subscription(s) => (title(s.provider), accounts(s), Some(s.provider)),
        };
        let mut routes = vec![ModelRoute {
            name: name.into(),
            accounts,
            active: true,
            source,
            setting: None,
            models: models.collect(),
        }];
        routes.extend(others(active));
        Event::Models { id, routes }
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

/// Subscriptions signed in here that do not answer this conversation.
fn others(active: Option<Provider>) -> impl Iterator<Item = ModelRoute> {
    // Codex and ChatGPT are two ways to use one sign-in.
    let same = move |provider| {
        active == Some(provider)
            || (active == Some(Provider::Codex) && provider == Provider::ChatGpt)
    };
    let found = subscription::ready_providers(subscription::variable);
    found
        .into_iter()
        .filter(move |provider| !same(*provider))
        .map(|provider| ModelRoute {
            name: title(provider).into(),
            accounts: Vec::new(),
            active: false,
            source: ModelSource::Unlisted,
            setting: Some(format!("PSYCHE_GATEWAY={}-subscription", provider.name())),
            models: Vec::new(),
        })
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
        assert_eq!(saved(&settings(Provider::ChatGpt), None), None);
        std::fs::write(
            folder.path().join("models_cache.json"),
            r#"{"models":[{"slug":"plum"}]}"#,
        )
        .unwrap();
        let models = saved(&settings(Provider::ChatGpt), None).unwrap();
        assert_eq!(models, [offered("plum")]);
        assert_eq!(saved(&settings(Provider::Claude), None), None);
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
