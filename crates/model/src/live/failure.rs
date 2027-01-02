// SPDX-License-Identifier: AGPL-3.0-only
use psys_outlets::model::Diagnostic;
use psys_types::{HttpFailure, ModelError};
use serde_json::Value;
use std::time::SystemTime;

pub(crate) fn later() -> ModelError {
    ModelError::Later { after_ms: None }
}

pub(super) fn invalid_wire() -> ModelError {
    ModelError::Fatal("Invalid model request".into())
}

/// Only for corrupt incoming data, never for request or credential checks.
pub(super) fn malformed() -> ModelError {
    ModelError::MalformedStream("Invalid model stream")
}

// A gateway hint must not park the caller longer than one silence window.
const MAX_RETRY_MS: u64 = 300_000;
/// An account with too many requests in flight frees a place quickly.
const CROWDED_MS: u64 = 2_000;

/// Only the owner of the account can change this, so nothing asks again.
const NO_CREDITS: &str = "This model service has no credits left. Add credits there, or choose another model. Psyche does not change the model by itself.";
const LIMITED: &str = "The usage limit of this model service is reached. Choose another model, or wait. Psyche does not change the model by itself.";
/// The provider's own words stay out of it, so it names the setting instead.
pub(super) const THINKING: &str = "The provider refused the thinking setting of this request. Choose another effort, or leave it to the provider.";
/// Between a fixed text and the time when the limit ends.
const RESET: &str = " It ends: ";

/// A long wait is a used up allowance, not a busy moment.
pub(super) fn limited(after_ms: u64, now: psys_types::At) -> Option<ModelError> {
    let until = now.0.saturating_add(after_ms);
    (after_ms > MAX_RETRY_MS).then(|| ModelError::Fatal(format!("{LIMITED}{RESET}{until}")))
}

pub(super) fn service_diagnostic(reason: &str) -> Option<Diagnostic> {
    let (text, resumes) = match reason.split_once(RESET) {
        Some((text, time)) => (text, Some(psys_types::At(time.parse().ok()?))),
        None => (reason, None),
    };
    let known = [NO_CREDITS, LIMITED].into_iter().find(|one| *one == text)?;
    Some(Diagnostic {
        text: known,
        resumes,
    })
}

const UNKNOWN_MODEL: &str = "Unknown model";
const CONTENT: &str = "Content refused";
const INPUT: &str = "Invalid model input";

/// What an official client cannot be asked at all.
pub(super) const BUDGET_RANGE: &str = "The Claude client changes a thinking budget below 1024 or not below the output limit. Choose one in between or an effort";
pub(super) const CLAUDE_THINKING: &str =
    "The Claude client accepts only a thinking budget, adaptive or off";
pub(super) const ANTIGRAVITY_LEVELS: &str =
    "The Antigravity client accepts only thinking effort levels";
pub(super) const GROK_LEVELS: &str = "The Grok client accepts only thinking effort levels";

/// Reasons of Psyche's own. They already say what to change.
const OWN: [&str; 5] = [
    THINKING,
    BUDGET_RANGE,
    CLAUDE_THINKING,
    ANTIGRAVITY_LEVELS,
    GROK_LEVELS,
];

/// What a person is told about a request that the service turned down.
pub(super) fn refusal(reason: &str) -> Diagnostic {
    let own = OWN.into_iter().find(|known| *known == reason);
    let text = own.unwrap_or(match reason {
        UNKNOWN_MODEL => {
            "The model service does not have this model. Check the model name, or choose another model."
        }
        INPUT => {
            "The model service did not accept the form of this request. The model may not support a setting or an attachment."
        }
        _ => "The model service declined to answer this request.",
    });
    Diagnostic {
        text,
        resumes: None,
    }
}

/// What the server asked for, in milliseconds.
fn retry_after(value: &str) -> Option<u64> {
    if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) {
        let seconds = value.parse::<u64>().unwrap_or(u64::MAX);
        return Some(seconds.saturating_mul(1000));
    }
    let until = httpdate::parse_http_date(value).ok()?;
    let wait = until.duration_since(SystemTime::now()).unwrap_or_default();
    Some(u64::try_from(wait.as_millis()).unwrap_or(u64::MAX))
}

fn retry_delay(value: &str) -> Option<u64> {
    retry_after(value).map(|wait| wait.min(MAX_RETRY_MS))
}

/// Describe an HTTP error reply for its receipt. Pass a null body before it is read.
/// Statuses such as 500, 503 and 504 can follow work that already began, so
/// only an explicit throttle proves that nothing was generated.
pub(super) fn http_failure(status: u16, body: &Value, retry: Option<&str>) -> HttpFailure {
    let error = body
        .pointer("/response/error")
        .or_else(|| body.get("error"))
        .unwrap_or(body);
    let throttled = [error, &error["code"], &error["type"], &body["code"]]
        .into_iter()
        .filter_map(Value::as_str)
        .any(|code| {
            matches!(
                code,
                "rate_limit_exceeded"
                    | "rate_limit_error"
                    | "overloaded"
                    | "overloaded_error"
                    | "concurrency_limit"
                    | "server_is_overloaded"
                    | "slow_down"
                    | "no_available_accounts"
            )
        });
    HttpFailure {
        status,
        retry_after_ms: retry.and_then(retry_after),
        declined: matches!(status, 425 | 429 | 529) || throttled,
    }
}

/// Never interpolate provider messages, credentials or request URLs into diagnostics.
pub(crate) fn classify(status: u16, body: &Value, retry: Option<&str>) -> ModelError {
    // Google puts the error of a stream into a list.
    let body = body.get(0).unwrap_or(body);
    let error = body
        .pointer("/response/error")
        .or_else(|| body.get("error"))
        .unwrap_or(body);
    let kind = error["type"].as_str().unwrap_or_default();
    // An event name alone is not a provider error. Flat error events can
    // still carry their own code or message without a nested error object.
    if status == 200
        && !error.is_string()
        && matches!(kind, "" | "error" | "response.failed")
        && !error["code"].is_string()
        && !error["message"].is_string()
    {
        return malformed();
    }
    // Some gateways name the error directly and put its message beside it.
    let flat = error.as_str();
    let code = flat.or_else(|| error["code"].as_str()).unwrap_or(kind);
    let message = flat.map_or(&error["message"], |_| &body["message"]);
    let message = message.as_str().unwrap_or_default().to_ascii_lowercase();
    // xAI puts its whole message where others have a code.
    let words = flat.map(str::to_ascii_lowercase).unwrap_or_default();
    // Some services name an empty balance an invalid request or nothing at all.
    if status == 402 || code == "insufficient_credits" {
        return ModelError::Fatal(NO_CREDITS.into());
    }
    if code == "concurrency_limit" {
        return ModelError::Later {
            after_ms: retry.and_then(retry_delay).or(Some(CROWDED_MS)),
        };
    }
    // A gateway may wrap account failures in invalid_request_error or HTTP 503.
    // They must never spend a private worker's per-source refusal budget.
    if matches!(status, 401 | 403)
        || matches!(
            code,
            "insufficient_quota"
                | "billing_error"
                | "authentication_error"
                | "permission_error"
                | "invalid_api_key"
                | "account_not_found"
                | "no_account"
                | "unknown_account"
                | "unauthorized"
        )
        || [
            "no such account",
            "account not found",
            "unknown account",
            "invalid api key",
            "login required",
        ]
        .iter()
        .any(|s| message.contains(s))
    {
        return ModelError::Fatal("Model access unavailable".into());
    }
    // A gateway can report exhausted capacity inside an invalid-request envelope.
    if matches!(
        code,
        "no_available_accounts" | "gateway_unavailable" | "account_unavailable"
    ) || [
        "no available account",
        "no eligible account",
        "gateway unavailable",
    ]
    .iter()
    .any(|phrase| message.contains(phrase))
    {
        return ModelError::Later {
            after_ms: retry.and_then(retry_delay),
        };
    }
    if matches!(status, 400 | 413 | 422 | 200)
        && (matches!(
            code,
            "context_length_exceeded"
                | "prompt_too_long"
                | "input_too_long"
                | "context_window_exceeded"
        ) || [
            "prompt is too long",
            "maximum context length",
            "exceeds the context window",
            "input exceeds the context window",
            "input is too long",
            // xAI
            "maximum prompt length",
            // Google
            "exceeds the maximum number of tokens allowed",
        ]
        .iter()
        .any(|phrase| message.contains(phrase) || words.contains(phrase))
            // Google on Vertex
            || message.contains("input token count")
                && message.contains("model only supports up to"))
    {
        return ModelError::TooLong;
    }
    if matches!(
        code,
        "model_not_found" | "invalid_model" | "unknown_model" | "unsupported_model"
    ) || (code == "not_found_error" && message.starts_with("model:"))
        || message.contains("unknown model")
        || message.contains("model not found")
    {
        return ModelError::Refused(UNKNOWN_MODEL.into());
    }
    if matches!(
        code,
        "content_policy_violation"
            | "content_filter"
            | "safety_violation"
            | "refusal"
            | "content_blocked"
    ) {
        return ModelError::Refused(CONTENT.into());
    }
    // Some services call a wrong address an invalid request. Its input is fine.
    if status == 404 {
        return unexplained(status);
    }
    if matches!(
        code,
        "invalid_request_error"
            | "invalid_request"
            | "invalid_value"
            | "invalid_json"
            | "invalid_json_schema"
            | "invalid_enum_value"
            | "invalid_type"
            | "missing_required_parameter"
            | "unknown_parameter"
            | "unsupported_value"
            | "malformed_request"
            | "invalid_prompt"
            | "invalid_tool_schema"
            | "invalid_parameter"
            | "unsupported_parameter"
    ) {
        return invalid_input(error, &message);
    }
    if matches!(status, 408 | 425 | 429 | 500 | 502..=504 | 529)
        || matches!(
            code,
            "rate_limit_exceeded"
                | "rate_limit_error"
                | "server_error"
                | "overloaded"
                | "overloaded_error"
                | "server_is_overloaded"
                | "slow_down"
                | "api_error"
        )
    {
        return ModelError::Later {
            after_ms: retry.and_then(retry_delay),
        };
    }
    // A provider-specific code can accompany a definitive request rejection.
    // Prefer the specific diagnoses above, including context and service errors.
    if status == 400 && matches!(kind, "invalid_request_error" | "invalid_request") {
        return invalid_input(error, &message);
    }
    unexplained(status)
}

/// A request that the provider refused for what it asks. Psyche sends every
/// thinking setting as it was chosen, so this says when that was the reason.
pub(super) fn invalid_input(error: &Value, message: &str) -> ModelError {
    let setting = error["param"].as_str().unwrap_or_default();
    let named = setting.contains("effort")
        || setting.starts_with("thinking")
        || setting.starts_with("reasoning")
        // Thinking blocks of earlier answers are input and no setting.
        || ["effort", "budget_tokens", "thinking.", "adaptive thinking"]
            .iter()
            .any(|sign| message.contains(sign));
    ModelError::Refused(if named { THINKING } else { INPUT }.into())
}

/// A failure nobody can place. Repeating the request may not help.
pub(super) fn unexplained(status: u16) -> ModelError {
    ModelError::Fatal(format!("Model unavailable (HTTP {status})"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_an_explicit_throttle_proves_that_nothing_was_generated() {
        for (status, body, declined) in [
            (429, Value::Null, true),
            (425, Value::Null, true),
            (529, Value::Null, true),
            (503, json!({"error":{"code":"server_is_overloaded"}}), true),
            (500, json!({"error":{"type":"overloaded_error"}}), true),
            (503, json!({"error":{"code":"overloaded"}}), true),
            (503, Value::Null, false),
            (500, json!({"error":{"code":"server_error"}}), false),
            (504, Value::Null, false),
            (408, Value::Null, false),
        ] {
            let failure = http_failure(status, &body, Some("900"));
            let expected = HttpFailure {
                status,
                // The receipt keeps the wait that the retry delay cuts short.
                retry_after_ms: Some(900_000),
                declined,
            };
            assert_eq!(failure, expected, "{body}");
        }
    }

    #[test]
    fn no_credits_a_full_account_and_a_full_service_are_three_different_things() {
        let of = |status, code: &str, retry| {
            classify(
                status,
                &json!({"error":{"type":"api_error","code":code}}),
                retry,
            )
        };
        let wait = |after_ms| ModelError::Later { after_ms };
        let spent = of(429, "insufficient_credits", Some("2"));
        assert_eq!(spent, ModelError::Fatal(NO_CREDITS.into()));
        // The status alone is enough, whatever the service calls it.
        for error in [
            Value::Null,
            json!({"code":"invalid_request_error","type":"unknown_error","message":"Insufficient Balance"}),
            json!({"code":402,"message":"Insufficient credits"}),
            json!({"type":"billing_error"}),
        ] {
            let spent = classify(402, &json!({"error":error}), None);
            assert_eq!(spent, ModelError::Fatal(NO_CREDITS.into()), "{error}");
        }
        assert_eq!(of(429, "concurrency_limit", None), wait(Some(CROWDED_MS)));
        assert_eq!(of(429, "concurrency_limit", Some("5")), wait(Some(5000)));
        assert_eq!(of(503, "overloaded", None), wait(None));
        assert_eq!(service_diagnostic(NO_CREDITS).unwrap().resumes, None);

        let now = psys_types::At(1000);
        assert_eq!(limited(MAX_RETRY_MS, now), None);
        let Some(ModelError::Fatal(why)) = limited(MAX_RETRY_MS + 1, now) else {
            panic!("a limit");
        };
        let told = service_diagnostic(&why).unwrap();
        assert_eq!(told.text, LIMITED);
        assert_eq!(told.resumes, Some(psys_types::At(MAX_RETRY_MS + 1001)));
        assert!(service_diagnostic("provider text").is_none());
    }

    #[test]
    fn a_wrong_model_or_address_is_told_apart_from_a_wrong_request() {
        for error in [
            json!({"code":"model_not_found"}),
            json!({"type":"invalid_request_error","message":"Unknown model: x"}),
        ] {
            let ModelError::Refused(why) = classify(404, &json!({"error":error}), None) else {
                panic!("{error}");
            };
            assert!(refusal(&why).text.contains("does not have this model"));
        }
        let address = json!({"error":{"type":"invalid_request_error","message":"Invalid URL"}});
        assert_eq!(classify(404, &address, None), unexplained(404));
        // A refused setting is named, and a reason of our own stays as it is.
        let effort = json!({"error":{"type":"invalid_request_error","param":"reasoning.effort"}});
        let ModelError::Refused(why) = classify(400, &effort, None) else {
            panic!("the request was refused");
        };
        assert!(refusal(&why).text.contains("thinking setting"));
        assert_eq!(refusal(GROK_LEVELS).text, GROK_LEVELS);
        // No words of a provider get through.
        assert!(!refusal("private words").text.contains("private"));
    }

    #[test]
    fn an_overload_inside_a_stream_is_tried_again() {
        for code in ["server_is_overloaded", "slow_down"] {
            for body in [
                json!({"type":"response.failed","response":{"error":{"code":code,"message":"Busy"}}}),
                json!({"type":"error","code":code,"message":"Busy"}),
            ] {
                assert_eq!(classify(200, &body, None), later(), "{body}");
                let wait = ModelError::Later {
                    after_ms: Some(2000),
                };
                assert_eq!(classify(200, &body, Some("2")), wait, "{body}");
            }
        }
    }

    #[test]
    fn a_length_refusal_of_gemini_or_xai_asks_to_shorten() {
        let gemini = "The input token count (1200000) exceeds the maximum number of tokens allowed (1048576).";
        let vertex = "Unable to submit request because the input token count is 32770 but the model only supports up to 32767.";
        let xai =
            "This model's maximum prompt length is 131072 but the request contains 150000 tokens.";
        let google =
            |text| json!({"error":{"code":400,"message":text,"status":"INVALID_ARGUMENT"}});
        for body in [
            google(gemini),
            google(vertex),
            json!([google(gemini)]),
            json!({"code":"Client specified an invalid argument","error":xai}),
            json!({"error":{"message":xai,"type":"invalid_request_error"}}),
        ] {
            assert_eq!(classify(400, &body, None), ModelError::TooLong, "{body}");
        }
        // Other complaints about tokens are about the request and not its length.
        let output = "max_output_tokens must be at most 8192, the model only supports up to 8192";
        assert_ne!(classify(400, &google(output), None), ModelError::TooLong);
    }

    #[test]
    fn only_context_errors_ask_the_loop_to_shorten() {
        for (status, error) in [
            (400, json!({"message":"prompt is too long: 12 > 10"})),
            (200, json!({"code":"context_length_exceeded"})),
        ] {
            assert_eq!(
                classify(status, &json!({"error":error}), None),
                ModelError::TooLong
            );
        }
        for status in [400, 401, 403, 413, 422] {
            assert!(matches!(
                classify(
                    status,
                    &json!({"error":{"message":"image too large"}}),
                    None
                ),
                ModelError::Fatal(_)
            ));
        }
        // The same two diagnoses from a gateway with flat errors.
        assert_eq!(
            classify(
                400,
                &json!({"error":"invalid_request","message":"prompt is too long"}),
                None
            ),
            ModelError::TooLong
        );
        assert_eq!(
            classify(400, &json!({"error":"rate_limit_exceeded"}), Some("2")),
            ModelError::Later {
                after_ms: Some(2000)
            }
        );
        assert_eq!(
            classify(429, &Value::Null, Some("12")),
            ModelError::Later {
                after_ms: Some(12000)
            }
        );
        assert!(matches!(
            classify(429, &json!({"error":{"code":"insufficient_quota"}}), None),
            ModelError::Fatal(_)
        ));
        assert_eq!(
            classify(
                200,
                &json!({"response":{"error":{"code":"server_error"}}}),
                None
            ),
            later()
        );
    }
}
