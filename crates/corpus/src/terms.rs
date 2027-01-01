// SPDX-License-Identifier: AGPL-3.0-only
//! Whose answers may not teach another model. This is asked when something is
//! taken out for training, and never when it is collected.
use crate::export::facts;
use psys_outlets::corpus::{Called, Step, StepKind};

/// The terms of these providers forbid training a competing model on what
/// theirs wrote. Each has the words that name its connections and its models.
const PROVIDERS: [(&str, &[&str]); 4] = [
    (
        "openai",
        &["openai", "chatgpt", "codex", "gpt", "o1", "o3", "o4"],
    ),
    (
        "anthropic",
        &["anthropic", "claude", "opus", "sonnet", "haiku", "fable"],
    ),
    ("google", &["google", "gemini", "antigravity"]),
    ("xai", &["xai", "grok"]),
];

/// These have `gpt` in their names and open weights.
const OPEN: [&str; 4] = ["oss", "neo", "neox", "j"];

/// The provider that this name of a connection or model belongs to, if it is
/// one of those that forbid learning from it.
#[must_use]
pub fn provider(name: &str) -> Option<&'static str> {
    let name = name.to_lowercase();
    let words: Vec<_> = name
        .split(|letter: char| !letter.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect();
    let open = words.windows(2).any(|pair| {
        let [family, kind] = pair else { return false };
        *family == "gpt" && OPEN.contains(kind)
    });
    let names = |known: &str| {
        words.iter().any(|word| match known {
            // `gpt4o` and `gpt-5` are one family.
            "gpt" => !open && word.strip_prefix("gpt").is_some_and(|rest| rest != "2"),
            _ => *word == known,
        })
    };
    let mut providers = PROVIDERS.iter();
    // `openai/gpt-oss-120b` names its maker, and may still be used.
    providers.find_map(|(provider, known)| {
        (!(open && *provider == "openai") && known.iter().any(|known| names(known)))
            .then_some(*provider)
    })
}

/// Whether the answer in this step may not teach another model: it came over a
/// connection or from a model of such a provider, or from one without a name.
#[must_use]
pub fn restricted(step: &Step) -> bool {
    let Some(call) = &step.call else {
        return false;
    };
    let nameless = |name: &str| name == Called::UNRECORDED;
    let asked = facts(step);
    // A gateway can answer under a name of its own.
    let asked = asked["asked_model"]
        .as_str()
        .filter(|_| step.kind == StepKind::Model);
    nameless(call.route())
        || nameless(call.model())
        || [Some(call.route()), Some(call.model()), asked]
            .into_iter()
            .flatten()
            .any(|name| provider(name).is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_provider_is_known_by_its_connections_and_its_models() {
        for (name, whose) in [
            ("codex", "openai"),
            ("ChatGPT", "openai"),
            ("openai/gpt-6.2-sol", "openai"),
            ("gpt4o-mini", "openai"),
            ("o3-mini", "openai"),
            ("claude", "anthropic"),
            ("us.anthropic.claude-opus-5-6", "anthropic"),
            ("sonnet", "anthropic"),
            ("gemini-decision-2", "google"),
            ("grok-5", "xai"),
        ] {
            assert_eq!(provider(name), Some(whose), "{name}");
        }
        for name in [
            "gateway",
            "local",
            "experiential/deepseek-flash-latest",
            "openai/gpt-oss-120b",
            "gpt-oss:20b",
            "gpt-j-6b",
            "gpt2",
            "qwen3-embedding",
            "bge-reranker-v2",
            "proto1",
            "octopus",
        ] {
            assert_eq!(provider(name), None, "{name}");
        }
    }
}
