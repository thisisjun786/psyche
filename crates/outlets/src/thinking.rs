// SPDX-License-Identifier: MIT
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
