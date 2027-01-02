// SPDX-License-Identifier: AGPL-3.0-only
//! Whether background work and decisions have a model that can answer. Their
//! route never falls back to the model of the conversation, so a wrong one is
//! only noticed once memory stays empty.
use crate::{
    calls::{Calls, Endpoint, MODEL, Plan, SETTING},
    config::{self, Format},
    subscription,
};
use psys_model::{Gateway, Listing, Offered, Provider, Subscription, judgment::JudgmentGateway};
use psys_types::{CallKind, ModelError};
use std::sync::Arc;

/// How many names of a list help to choose one.
const SHOWN: usize = 5;
const NEVER: &str = "The model of the conversation never stands in.";

/// One model on one connection, with the work it does.
struct Used {
    endpoint: Option<Endpoint>,
    model: String,
    work: Vec<&'static str>,
}

/// One line for each route that cannot work, without any key or address. This
/// asks no model anything.
pub(super) async fn warnings() -> Vec<String> {
    let mut found = match planned() {
        Ok(Some((calls, plan))) => background(&calls, &plan).await,
        Ok(None) => vec![],
        Err(why) => vec![format!("background work cannot run: {why}. {NEVER}")],
    };
    match JudgmentGateway::from_env() {
        Ok(None) => {}
        Ok(Some(judge)) if judge.reachable().await => {}
        Ok(Some(judge)) => found.push(format!(
            "decisions go to {} at PSYCHE_JUDGMENT_URL, and nothing answers there. Start that server or correct the address. {NEVER}",
            judge.model().escape_debug()
        )),
        Err(why) => found.push(format!("no conversation can start: {why}")),
    }
    found
}

/// The routes of the next conversation. `None` without any gateway or sign-in.
fn planned() -> Result<Option<(Calls, Plan)>, String> {
    let calls = Calls::from_env()?;
    let format = calls
        .chat_format()
        .or_else(|| Some(config::model(None).ok()?.format))
        // Only the model is missing then, and an option can still name it.
        .or_else(|| {
            (std::env::var("PSYCHE_FORMAT").ok()? == "anthropic-messages")
                .then_some(Format::Messages)
        })
        .unwrap_or(Format::Responses);
    let plan = calls.plan(format, "", "", None, 0)?;
    if plan.routes().any(|route| route.endpoint.is_none())
        && let Err(why) = config::gateway()
    {
        let chosen = |name| std::env::var_os(name).is_some();
        return if chosen("ICARUS_BASE_URL") || chosen("PSYCHE_GATEWAY") {
            Err(why.into())
        } else {
            Ok(None)
        };
    }
    Ok(Some((calls, plan)))
}

fn used(plan: &Plan) -> Vec<Used> {
    let kinds = CallKind::ALL
        .into_iter()
        .filter(|kind| *kind != CallKind::Chat);
    let kinds = kinds.map(|kind| (kind.name(), plan.route(kind)));
    let mut all: Vec<Used> = vec![];
    for (work, route) in kinds.chain([("decisions", &plan.background)]) {
        let model = &route.profile.model;
        match all
            .iter_mut()
            .find(|one| one.endpoint == route.endpoint && one.model == *model)
        {
            Some(one) => one.work.push(work),
            None => all.push(Used {
                endpoint: route.endpoint.clone(),
                model: model.clone(),
                work: vec![work],
            }),
        }
    }
    all
}

async fn background(calls: &Calls, plan: &Plan) -> Vec<String> {
    let mut asked: Vec<(Option<Endpoint>, Result<Listing, ModelError>)> = vec![];
    let mut found = vec![];
    for one in used(plan) {
        let problem = match &one.endpoint {
            Some(Endpoint::Subscription(settings)) => signed_in(settings, &one.model),
            Some(Endpoint::Service(service)) => service
                .serves(&one.model)
                .is_none()
                .then(|| format!("{} does not offer that model", service.name())),
            http => {
                if asked.iter().all(|(known, _)| known != http) {
                    let listing = match open(http, plan.format) {
                        Ok(gateway) => Ok(gateway.listing().await),
                        Err(error) => Err(error),
                    };
                    asked.push((http.clone(), listing));
                }
                let (_, listing) = asked
                    .iter()
                    .find(|(known, _)| known == http)
                    .expect("asked");
                let place = match http {
                    None => "the gateway at ICARUS_BASE_URL".into(),
                    Some(_) => format!("its endpoint in {SETTING}"),
                };
                match listing {
                    Ok(listing) => answered(listing, &one.model, calls.usual(&one.model), &place),
                    Err(ModelError::Fatal(why)) => Some(format!("{place} cannot be used ({why})")),
                    Err(_) => Some(format!("{place} cannot be used")),
                }
            }
        };
        if let Some(problem) = problem {
            found.push(format!(
                "background work ({}) uses {}, but {problem}. Set {MODEL} to a model that works there, or give these kinds their own model and endpoint in {SETTING}. {NEVER}",
                one.work.join(", "),
                one.model.escape_debug()
            ));
        }
    }
    found
}

fn open(endpoint: &Option<Endpoint>, format: Format) -> Result<Gateway, ModelError> {
    match endpoint {
        Some(endpoint) => endpoint.open(""),
        None => Gateway::from_env(format, String::new(), Arc::new(crate::live::Wall), |_| {}),
    }
}

/// What is wrong with this model, as far as the answer tells.
fn answered(listing: &Listing, model: &str, usual: bool, place: &str) -> Option<String> {
    match listing {
        Listing::Models(offered) if offered.iter().any(|one| names(&one.id, model)) => None,
        Listing::Models(offered) => Some(format!("{place} does not list it{}", examples(offered))),
        Listing::KeyRefused => Some(format!("{place} refuses the key")),
        Listing::Unreachable => Some(format!("nothing answers at {place}")),
        // A model that someone chose is theirs to know. The built-in one is a guess.
        Listing::Unlisted => usual
            .then(|| format!("nobody chose that model and {place} does not say which ones it has")),
    }
}

/// A provider may list only the dated name of a model that it also serves
/// without the date.
fn names(listed: &str, model: &str) -> bool {
    listed == model
        || listed
            .strip_prefix(model)
            .and_then(|rest| rest.strip_prefix('-'))
            .is_some_and(|date| {
                date.chars().all(|c| c.is_ascii_digit() || c == '-')
                    && date.chars().filter(char::is_ascii_digit).count() == 8
            })
}

fn examples(offered: &[Offered]) -> String {
    let shown: Vec<_> = offered.iter().take(SHOWN).map(|m| m.id.as_str()).collect();
    match offered.len().saturating_sub(SHOWN) {
        _ if shown.is_empty() => String::new(),
        0 => format!(" (it lists {})", shown.join(", ")),
        more => format!(" (it lists {} and {more} more)", shown.join(", ")),
    }
}

fn signed_in(settings: &Subscription, model: &str) -> Option<String> {
    let title = subscription::title(settings.provider);
    subscription::unusable(settings, &subscription::variable)
        .or_else(|| subscription::obstacle(settings, model))
        .map(|why| format!("{title} cannot answer now ({why})"))
        .or_else(|| {
            let saved = crate::catalog::saved(settings).unwrap_or_default();
            let known = saved.iter().any(|one| one.id == model) || makes(settings.provider, model);
            (!known).then(|| format!("{title} has no such model"))
        })
}

/// Whether the name can be one of this provider. Its clients do not list what
/// they serve, so only the model of another maker stands out.
fn makes(provider: Provider, model: &str) -> bool {
    let makers: &[&str] = match provider {
        Provider::Claude => &["claude", "opus", "sonnet", "haiku", "fable"],
        Provider::ChatGpt | Provider::Codex => &["gpt", "codex", "o1", "o3", "o4"],
        Provider::Grok | Provider::GrokDirect => &["grok"],
        Provider::Antigravity => &["gemini", "claude", "gpt"],
    };
    makers.iter().any(|maker| model.starts_with(maker))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listing(ids: &[&str]) -> Listing {
        let offered = ids.iter().map(|id| Offered {
            id: (*id).into(),
            efforts: None,
        });
        Listing::Models(offered.collect())
    }

    #[test]
    fn only_a_model_that_cannot_be_counted_on_is_a_problem() {
        let problem = |listing: &Listing, usual| answered(listing, "plum-5", usual, "it");
        for fine in [listing(&["pear", "plum-5"]), listing(&["plum-5-20261101"])] {
            assert_eq!(problem(&fine, true), None);
        }
        // A newer model or a variant is another model.
        let other = problem(&listing(&["plum-5-6", "plum-5-small"]), false).unwrap();
        assert_eq!(
            other,
            "it does not list it (it lists plum-5-6, plum-5-small)"
        );
        let many = problem(&listing(&["a", "b", "c", "d", "e", "f", "g"]), false).unwrap();
        assert!(
            many.ends_with("(it lists a, b, c, d, e and 2 more)"),
            "{many}"
        );
        assert_eq!(
            problem(&listing(&[]), false).unwrap(),
            "it does not list it"
        );
        assert_eq!(problem(&Listing::Unlisted, false), None);
        assert!(problem(&Listing::Unlisted, true).is_some());
        for broken in [Listing::KeyRefused, Listing::Unreachable] {
            assert!(problem(&broken, false).is_some());
        }
    }

    #[test]
    fn a_subscription_has_only_models_of_its_makers() {
        assert!(makes(Provider::Claude, "haiku"));
        assert!(makes(Provider::ChatGpt, "gpt-9-new"));
        assert!(makes(Provider::Antigravity, "claude-opus-5-6"));
        for provider in [Provider::Claude, Provider::ChatGpt, Provider::Antigravity] {
            assert!(!makes(provider, "deepseek-flash-latest"));
        }
    }
}
