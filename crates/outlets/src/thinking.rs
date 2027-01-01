// SPDX-License-Identifier: AGPL-3.0-only
//! Portable thinking settings and the protocols that can carry them.
use psys_types::{Format, Json};

/// What a gateway speaks. Chat Completions requests are translated from the
/// recorded Responses form, so both share one journal [`Format`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Protocol {
    Messages,
    Responses,
    Chat,
}

impl Protocol {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Messages => "anthropic-messages",
            Self::Responses => "openai-responses",
            Self::Chat => "openai-chat",
        }
    }

    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        [Self::Messages, Self::Responses, Self::Chat]
            .into_iter()
            .find(|protocol| protocol.name() == name)
    }

    #[must_use]
    pub const fn format(self) -> Format {
        match self {
            Self::Messages => Format::Messages,
            Self::Responses | Self::Chat => Format::Responses,
        }
    }
}

pub const EFFORTS: [&str; 6] = ["minimal", "low", "medium", "high", "xhigh", "max"];

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Thinking {
    /// Send no setting. The provider decides.
    Default,
    Off,
    /// Often one of [`EFFORTS`]. The provider says whether its model takes it.
    Effort(String),
    BudgetTokens(u32),
}

impl Thinking {
    /// Read `default`, `off` or an effort level. A level that Psyche has not
    /// heard of is read too, because a provider may add one at any time.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "default" => Some(Self::Default),
            "off" | "none" => Some(Self::Off),
            level => {
                let word = !level.is_empty() && !level.contains(char::is_whitespace);
                word.then(|| Self::Effort(level.to_owned()))
            }
        }
    }

    /// The effort and thinking object recorded with a request.
    #[must_use]
    pub fn settings(&self) -> (String, Option<Json>) {
        match self {
            Self::Default => (String::new(), None),
            Self::Off => ("none".into(), None),
            Self::Effort(level) => (level.clone(), None),
            Self::BudgetTokens(tokens) => (
                String::new(),
                Some(Json(format!(
                    r#"{{"type":"enabled","budget_tokens":{tokens}}}"#
                ))),
            ),
        }
    }
}

/// The family and version in a Claude model name, such as `opus` and 5.6.
fn claude(model: &str) -> Option<(&str, (u32, u32))> {
    let (_, name) = model.rsplit_once("claude-")?;
    let mut parts = name.split(['-', '.', '@', ':', '[']);
    let family = parts.next()?;
    // A longer number is a date.
    let mut number = || parts.next().filter(|n| n.len() < 3)?.parse().ok();
    let major = number()?;
    Some((family, (major, number().unwrap_or(0))))
}

/// The version in a GPT model name, such as 6.2 in `gpt-6.2-sol`.
fn gpt(model: &str) -> Option<(u32, u32)> {
    let name = model.rsplit('/').next()?.strip_prefix("gpt-")?;
    let version = name.split('-').next()?;
    let (major, minor) = version.split_once('.').unwrap_or((version, "0"));
    Some((major.parse().ok()?, minor.parse().ok()?))
}

/// Whether this model reads top-level instructions after the conversation,
/// where no cache discount reaches them. OpenAI documents this from GPT-6.2 on.
#[must_use]
pub fn instructions_come_last(model: &str) -> bool {
    gpt(model).is_some_and(|version| version >= (6, 2))
}

/// Whether Anthropic documents that this model cannot stop thinking. This is for
/// defaults that nobody chose. A chosen setting is sent as it is.
#[must_use]
pub fn always_thinks(model: &str) -> bool {
    claude(model).is_some_and(|(family, version)| match family {
        "fable" | "mythos" => true,
        "opus" | "sonnet" => ((5, 5)..(6, 0)).contains(&version),
        _ => false,
    })
}

/// Whether Anthropic documents that this model takes effort levels and no token
/// budget. This is for defaults, as in [`always_thinks`].
#[must_use]
pub fn only_levels(model: &str) -> bool {
    claude(model).is_some_and(|(_, version)| version >= (4, 7))
}

/// An explicit token budget in a recorded thinking object.
#[must_use]
pub fn budget(thinking: Option<&Json>) -> Option<u32> {
    #[derive(serde::Deserialize)]
    struct Budget {
        budget_tokens: u32,
    }
    serde_json::from_str::<Budget>(&thinking?.0)
        .ok()
        .map(|value| value.budget_tokens)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_defaults_follow_the_published_table() {
        // Model, whether it always thinks, whether it takes only levels.
        for (model, always, levels) in [
            ("claude-fable-5-2", true, true),
            ("claude-mythos-5", true, true),
            ("claude-mythos-preview", false, false),
            ("claude-opus-5-6", true, true),
            ("us.anthropic.claude-sonnet-5-6", true, true),
            ("anthropic/claude-opus-5.5", true, true),
            ("claude-opus-5-6[1m]", true, true),
            ("claude-haiku-5-5", false, true),
            ("claude-opus-5", false, true),
            ("claude-opus-5-20260601", false, true),
            ("claude-opus-4-8", false, true),
            ("claude-opus-4-7", false, true),
            ("claude-opus-4-6", false, false),
            ("claude-haiku-4-5-20251001", false, false),
            ("deepseek-flash-latest", false, false),
        ] {
            assert_eq!(always_thinks(model), always, "{model}");
            assert_eq!(only_levels(model), levels, "{model}");
        }
    }

    #[test]
    fn gpt_versions_are_compared_as_numbers() {
        for model in ["gpt-6.2-sol", "openai/gpt-6.3-astra", "gpt-6.10", "gpt-7"] {
            assert!(instructions_come_last(model), "{model}");
        }
        for model in [
            "gpt-6-luna",
            "gpt-6.1-sol",
            "gpt-5.6",
            "gpt-x",
            "o3",
            "my-gpt-7",
        ] {
            assert!(!instructions_come_last(model), "{model}");
        }
    }

    #[test]
    fn any_level_and_only_exact_protocol_names_are_read() {
        for name in ["", " ", "very high"] {
            assert_eq!(Thinking::parse(name), None);
        }
        for name in ["max", "extreme"] {
            assert_eq!(Thinking::parse(name), Some(Thinking::Effort(name.into())));
        }
        assert_eq!(Thinking::parse("none"), Some(Thinking::Off));
        for protocol in [Protocol::Messages, Protocol::Responses, Protocol::Chat] {
            assert_eq!(Protocol::parse(protocol.name()), Some(protocol));
        }
        assert_eq!(Protocol::parse("openai"), None);
    }

    #[test]
    fn a_recorded_budget_is_read_back_and_other_objects_are_not_budgets() {
        let (effort, object) = Thinking::BudgetTokens(2048).settings();
        assert_eq!(effort, "");
        assert_eq!(budget(object.as_ref()), Some(2048));
        assert_eq!(budget(Some(&Json(r#"{"type":"adaptive"}"#.into()))), None);
        assert_eq!(budget(None), None);
    }
}
