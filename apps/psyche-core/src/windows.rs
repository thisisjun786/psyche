// SPDX-License-Identifier: AGPL-3.0-only
//! Context sizes of known models, so a long conversation is shortened before
//! the provider refuses it. A size that is too small only shortens earlier.
//! A name missing here has no default and waits for the refusal.
use crate::calls::Endpoint;
use psys_model::Provider;
use std::{ffi::OsStr, sync::Arc};

const SETTING: &str = "PSYCHE_CONTEXT_WINDOW";

/// Exact names from the providers' documentation, read in December 2026 and
/// January 2027.
const KNOWN: &[(u64, &[&str])] = &[
    // The API takes more, but charges every token of a longer request at a
    // higher rate. This is also the usual window of the `codex` client.
    (
        272_000,
        &[
            "gpt-6-astra",
            "gpt-6-luna",
            "gpt-6-sol",
            "gpt-6.1-sol",
            "gpt-6.1-terra",
            "gpt-6.2-astra",
            "gpt-6.2-sol",
            "gpt-6.3-astra",
        ],
    ),
    (
        1_000_000,
        &[
            "claude-fable-5",
            "claude-fable-5-1",
            "claude-fable-5-2",
            "claude-haiku-5-5",
            "claude-opus-4-6",
            "claude-opus-4-7",
            "claude-opus-4-8",
            "claude-opus-5",
            "claude-opus-5-5",
            "claude-opus-5-6",
            "claude-sonnet-4-6",
            "claude-sonnet-5",
            "claude-sonnet-5-5",
            "claude-sonnet-5-6",
            "deepseek-flash",
            "deepseek-flash-latest",
            "deepseek-v4-flash",
        ],
    ),
    (500_000, &["grok-4.5", "grok-4.6"]),
    (
        1_048_576,
        &[
            "gemini-4-carbon",
            "gemini-4-hydrogen",
            "gemini-4-neon",
            "gemini-helium",
            "deepseek-v4.1-flash",
            "deepseek-v4.1-flash-abliterated",
            "deepseek-v4.1-flash-abliterated-fast",
            "deepseek-v4.1-flash-abliterated-value",
            "deepseek-v4.1-flash-fast",
            "deepseek-v4.1-flash-value",
        ],
    ),
    (200_000, &["claude-haiku-4-5"]),
];

/// Known models of one provider, the latest first. Its plan may lack some.
pub(crate) fn names(provider: Provider) -> impl Iterator<Item = &'static str> {
    let (short, part): (&[&str], _) = match provider {
        // The official client resolves these to the current models.
        Provider::Claude => (&["opus", "sonnet", "haiku"], "claude-"),
        Provider::ChatGpt | Provider::Codex => (&[], "gpt-"),
        Provider::Grok | Provider::GrokDirect => (&[], "grok-"),
        Provider::Antigravity => (&[], "gemini-"),
    };
    let known = KNOWN.iter().flat_map(|(_, names)| names.iter().rev());
    let own = known.filter(move |name| name.starts_with(part));
    short.iter().chain(own).copied()
}

/// The providers that make models with such a name. `None` if the name does not
/// tell, as with most names on a gateway.
pub(crate) fn makers(model: &str) -> Option<&'static [Provider]> {
    let name = model.to_ascii_lowercase();
    let starts = |parts: &[&str]| parts.iter().any(|part| name.starts_with(part));
    if starts(&["claude-"]) || ["opus", "sonnet", "haiku"].contains(&&*name) {
        Some(&[Provider::Claude])
    } else if starts(&["gpt-oss"]) {
        // Anyone can serve these.
        None
    } else if starts(&["gpt-"]) {
        Some(&[Provider::ChatGpt, Provider::Codex])
    } else if starts(&["grok-"]) {
        Some(&[Provider::Grok, Provider::GrokDirect])
    } else if starts(&["gemini-"]) {
        Some(&[Provider::Antigravity])
    } else {
        None
    }
}

/// The ending that asks the official Claude client for the long window.
const LONG: &str = "[1m]";

fn known(model: &str, subscription: Option<Provider>) -> Option<u64> {
    // A gateway can put the provider before the name.
    let name = model.rsplit('/').next().unwrap_or(model);
    if name.ends_with(LONG) {
        return Some(1_000_000);
    }
    let claude = subscription == Some(Provider::Claude);
    let same = |known: &&str| {
        // The client resolves a short name to the current model.
        let family = known.strip_prefix("claude-").filter(|_| claude);
        *known == name || family.and_then(|rest| rest.split('-').next()) == Some(name)
    };
    KNOWN
        .iter()
        .find(|(_, names)| names.iter().any(&same))
        .map(|(window, _)| *window)
}

/// The host's setting always wins over the known size.
#[derive(Clone, Default)]
pub(crate) struct Windows {
    pub setting: Option<u64>,
    subscription: Option<Provider>,
    /// Which subscription answers now, where a session can change it.
    serving: Option<Arc<Serving>>,
}

type Serving = dyn Fn() -> Option<Provider> + Send + Sync;

impl Windows {
    pub fn from_env() -> Result<Self, String> {
        Self::read(std::env::var_os(SETTING).as_deref())
    }

    fn read(setting: Option<&OsStr>) -> Result<Self, String> {
        let tokens = |value: &OsStr| value.to_str()?.parse().ok().filter(|&n| n > 0);
        let setting = setting
            .map(|value| {
                tokens(value).ok_or_else(|| format!("{SETTING} must be a positive token count"))
            })
            .transpose()?;
        Ok(Self {
            setting,
            ..Self::default()
        })
    }

    /// Follow the connection that serves a call. `None` is the shared one.
    pub fn through(&self, endpoint: Option<&Endpoint>) -> Self {
        let subscription = match endpoint {
            Some(Endpoint::Subscription(subscription)) => Some(subscription.provider),
            Some(Endpoint::Http(_) | Endpoint::Service(_)) => None,
            None => crate::subscription::selected(|name| std::env::var(name).ok())
                .ok()
                .flatten(),
        };
        Self {
            setting: self.setting,
            subscription,
            serving: None,
        }
    }

    /// Ask for the connection each time, since it can change.
    pub fn following(
        &self,
        serving: impl Fn() -> Option<Provider> + Send + Sync + 'static,
    ) -> Self {
        Self {
            serving: Some(Arc::new(serving)),
            ..self.clone()
        }
    }

    pub fn of(&self, model: &str) -> Option<u64> {
        self.setting.or_else(|| {
            let serving = self.serving.as_ref();
            known(model, serving.map_or(self.subscription, |ask| ask()))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_known_model_has_a_window_and_the_setting_wins() {
        let unset = |model, subscription| {
            let windows = Windows {
                subscription,
                ..Windows::read(None).unwrap()
            };
            windows.of(model)
        };
        let set = |value| Windows::read(Some(OsStr::new(value)));
        for (model, size) in [
            ("claude-opus-5-6", Some(1_000_000)),
            ("claude-haiku-4-5", Some(200_000)),
            ("gpt-6.2-sol", Some(272_000)),
            ("experiential/deepseek-flash-latest", Some(1_000_000)),
            ("grok-4.6", Some(500_000)),
            ("gemini-4-neon", Some(1_048_576)),
            ("deepseek-v4.1-flash-value", Some(1_048_576)),
            ("deepseek/deepseek-v4.1-flash", Some(1_048_576)),
            // Similar names can be other models.
            ("claude-opus-5-6-mini", None),
            ("gpt-6.2-sol-32k", None),
            ("opus", None),
            ("fixture", None),
            ("", None),
        ] {
            assert_eq!(unset(model, None), size, "{model}");
            assert_eq!(set("4096").unwrap().of(model), Some(4096));
        }
        // A subscription has the window of the model and no smaller one.
        for (model, size) in [
            ("claude-opus-5-6", Some(1_000_000)),
            ("claude-sonnet-4-6[1m]", Some(1_000_000)),
            ("opus", Some(1_000_000)),
            ("haiku", Some(1_000_000)),
            ("opus[1m]", Some(1_000_000)),
            ("claude-haiku-4-5", Some(200_000)),
            ("claude-next", None),
        ] {
            assert_eq!(unset(model, Some(Provider::Claude)), size, "{model}");
        }
        assert_eq!(unset("gpt-6.2-sol", Some(Provider::Codex)), Some(272_000));
        for bad in ["", "0", "-1", "many"] {
            assert!(set(bad).is_err());
        }
    }

    #[test]
    fn only_a_name_that_one_maker_uses_points_to_its_provider() {
        let first = |model| makers(model).map(|all| all[0]);
        for (model, provider) in [
            ("claude-opus-5-6", Some(Provider::Claude)),
            ("Opus", Some(Provider::Claude)),
            ("gpt-6.2-sol", Some(Provider::ChatGpt)),
            ("grok-4.6", Some(Provider::Grok)),
            ("gemini-4-neon", Some(Provider::Antigravity)),
            // Any gateway can serve these.
            ("gpt-oss-120b", None),
            ("experiential/deepseek-flash-latest", None),
            ("anthropic/claude-opus-5-6", None),
            ("opus-mini", None),
        ] {
            assert_eq!(first(model), provider, "{model}");
        }
    }
}
