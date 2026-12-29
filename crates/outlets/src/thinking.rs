// SPDX-License-Identifier: AGPL-3.0-only
//! Portable thinking settings and the protocols that can carry them.
use psyche_types::{Format, Json};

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

/// Anthropic refuses a smaller explicit budget.
const MESSAGES_MINIMUM: u32 = 1024;

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Thinking {
    /// Send no setting. The provider decides.
    Default,
    Off,
    /// One of [`EFFORTS`]. Providers may support only some of them.
    Effort(String),
    BudgetTokens(u32),
}

impl Thinking {
    /// Read `default`, `off` or an effort level.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "default" => Some(Self::Default),
            "off" => Some(Self::Off),
            level => EFFORTS
                .contains(&level)
                .then(|| Self::Effort(level.to_owned())),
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

    /// Check before any request that the protocol can carry this setting.
    pub fn check(&self, protocol: Protocol, max_output: u32) -> Result<(), String> {
        let Self::BudgetTokens(tokens) = *self else {
            return Ok(());
        };
        if tokens == 0 {
            return Err("budget_tokens must be positive. Use \"off\" to disable thinking".into());
        }
        if protocol == Protocol::Responses {
            return Err(
                "openai-responses accepts only effort levels, not budget_tokens. Set an effort level or use anthropic-messages or openai-chat"
                    .into(),
            );
        }
        if protocol == Protocol::Messages && tokens < MESSAGES_MINIMUM {
            return Err(format!(
                "anthropic-messages requires at least {MESSAGES_MINIMUM} budget_tokens"
            ));
        }
        if tokens >= max_output {
            return Err(format!(
                "budget_tokens ({tokens}) must be less than max_output_tokens ({max_output})"
            ));
        }
        Ok(())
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

/// Settings that Anthropic documents as an error for a model. A probe on the
/// route knows better than this list, and an unknown model passes.
///
/// # Errors
/// Fails if the Messages API refuses the setting for this model.
pub fn check_claude(
    model: &str,
    effort: &str,
    thinking: Option<&Json>,
) -> Result<(), &'static str> {
    let Some((family, version)) = claude(model) else {
        return Ok(());
    };
    let always = match family {
        "fable" | "mythos" => true,
        "opus" | "sonnet" => ((5, 5)..(6, 0)).contains(&version),
        _ => false,
    };
    #[derive(serde::Deserialize)]
    struct Kind {
        r#type: String,
    }
    let object = thinking.and_then(|raw| serde_json::from_str::<Kind>(&raw.0).ok());
    if effort == "none" || object.is_some_and(|object| object.r#type == "disabled") {
        return if always { Err(ALWAYS_THINKS) } else { Ok(()) };
    }
    if budget(thinking).is_some() && version >= (4, 7) {
        return Err(NO_BUDGET);
    }
    Ok(())
}

/// Shown for a request that was not sent.
pub const ALWAYS_THINKS: &str =
    "This Claude model cannot turn thinking off. Use low or default instead.";
/// Shown for a request that was not sent.
pub const NO_BUDGET: &str =
    "This Claude model does not accept a thinking token budget. Use an effort level instead.";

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
    fn a_budget_needs_a_protocol_that_carries_it_and_room_for_an_answer() {
        use Protocol::*;
        for (tokens, protocol, limit, refusal) in [
            (0, Messages, 4096, Some("positive")),
            (0, Chat, 4096, Some("positive")),
            (2048, Responses, 4096, Some("only effort levels")),
            (1023, Messages, 4096, Some("at least 1024")),
            (4096, Messages, 4096, Some("less than max_output_tokens")),
            (5000, Chat, 4096, Some("less than max_output_tokens")),
            (4095, Messages, 4096, None),
            (1, Chat, 4096, None),
        ] {
            let result = Thinking::BudgetTokens(tokens).check(protocol, limit);
            match refusal {
                None => assert_eq!(result, Ok(())),
                Some(reason) => assert!(result.unwrap_err().contains(reason)),
            }
        }
        for protocol in [Messages, Responses, Chat] {
            for name in ["default", "off", "low", "max"] {
                let setting = Thinking::parse(name).unwrap();
                assert_eq!(setting.check(protocol, 1), Ok(()));
            }
        }
    }

    #[test]
    fn claude_settings_follow_the_published_table() {
        let object = Thinking::BudgetTokens(2048).settings().1;
        let disabled = Some(Json(r#"{"type":"disabled"}"#.into()));
        // Model, whether thinking can be off, whether it takes a budget.
        for (model, off, budget) in [
            ("claude-fable-5-2", false, false),
            ("claude-mythos-5", false, false),
            ("claude-mythos-preview", true, true),
            ("claude-opus-5-6", false, false),
            ("us.anthropic.claude-sonnet-5-6", false, false),
            ("anthropic/claude-opus-5.5", false, false),
            ("claude-opus-5-6[1m]", false, false),
            ("claude-haiku-5-5", true, false),
            ("claude-opus-5", true, false),
            ("claude-opus-5-20260601", true, false),
            ("claude-opus-4-8", true, false),
            ("claude-opus-4-7", true, false),
            ("claude-opus-4-6", true, true),
            ("claude-haiku-4-5-20251001", true, true),
            ("deepseek-flash-latest", true, true),
        ] {
            assert_eq!(check_claude(model, "none", None).is_ok(), off, "{model}");
            let object_off = check_claude(model, "", disabled.as_ref());
            assert_eq!(object_off.is_ok(), off, "{model}");
            let refused = check_claude(model, "", object.as_ref());
            assert_eq!(refused.is_ok(), budget, "{model}");
            assert_eq!(check_claude(model, "low", None), Ok(()), "{model}");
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
    fn only_known_levels_and_exact_protocol_names_are_read() {
        for name in ["none", "High", "", "extreme"] {
            assert_eq!(Thinking::parse(name), None);
        }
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
