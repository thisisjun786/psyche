// SPDX-License-Identifier: AGPL-3.0-only
//! The two published forms of a decision request. A provider receives only the
//! authorized prompts and typed alternatives. Scope, filtering thresholds and
//! local deadlines stay with the caller.
mod openai;
mod system_one;

pub(super) use system_one::picture;

use psys_outlets::judgment::*;
use psys_types::Usage;
use serde_json::Value;
use std::io::Write;

pub(super) const MAX_BYTES: usize = 1 << 20;
/// A request with a picture may be larger. Its answer may not.
const MAX_PICTURE_BYTES: usize = 24 << 20;

/// The published form that an endpoint speaks.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum DecisionProtocol {
    /// Used by TypeSafe, Perplexity, OpenRouter and Clef.
    #[default]
    SystemOne,
    /// OpenAI's `/v1/decisions`. It has no boxes.
    OpenAi,
}

impl DecisionProtocol {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::SystemOne => "system-one",
            Self::OpenAi => "openai-decisions",
        }
    }

    pub(super) fn from_name(name: &str) -> Option<Self> {
        [Self::SystemOne, Self::OpenAi]
            .into_iter()
            .find(|protocol| protocol.name() == name)
    }
}

/// Both forms want a text to judge apart from the questions. The inputs that
/// questions share go there. Without any, every prompt carries its own.
const STATE: &str = "Each question contains everything needed to answer it.";

pub(super) struct Body {
    pub bytes: Vec<u8>,
    limit: usize,
}

impl Body {
    pub fn new(limit: usize) -> Self {
        Self {
            bytes: Vec::new(),
            limit,
        }
    }
}

impl Write for Body {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > self.limit - self.bytes.len() {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub(super) struct Encoded {
    pub body: String,
    /// The picture needs a header of its own.
    pub picture: bool,
}

pub(super) enum Unsent {
    /// The questions contradict themselves or are too large.
    Invalid,
    /// This protocol cannot express one of them.
    Unsupported,
}

/// Names in a request, so that the caller's own numbers stay here.
fn name(index: usize) -> String {
    format!("q{index}")
}

pub(super) fn encode(
    protocol: DecisionProtocol,
    model: &str,
    questions: &[JudgmentQuestion],
    pictures: &[&str],
) -> Result<Encoded, Unsent> {
    // Bound the inputs before cloning them for the shared validator.
    let size: usize = questions
        .iter()
        .map(|q| {
            q.prompt.len()
                + q.inputs
                    .iter()
                    .map(|input| match &input.given {
                        Given::Text(text) => text.len(),
                        Given::List(texts) => texts.iter().map(String::len).sum(),
                    })
                    .sum::<usize>()
                + match &q.primitive {
                    Primitive::Choice { options } => options.iter().map(String::len).sum(),
                    Primitive::Box { images } => images.iter().map(String::len).sum(),
                    Primitive::Noul | Primitive::Score { .. } => 0,
                }
        })
        .sum();
    if size > MAX_PICTURE_BYTES {
        return Err(Unsent::Invalid);
    }
    JudgmentBatchRequest {
        questions: questions.to_vec(),
    }
    .validate()
    .map_err(|_| Unsent::Invalid)?;
    for question in questions {
        let fits = match &question.primitive {
            Primitive::Choice { options } => options.len() <= 255,
            Primitive::Score { grades } => grades.len() <= 10,
            Primitive::Noul | Primitive::Box { .. } => true,
        };
        if !fits {
            return Err(Unsent::Unsupported);
        }
    }
    let mut body = Body::new(MAX_PICTURE_BYTES);
    let picture = match protocol {
        DecisionProtocol::SystemOne => system_one::encode(model, questions, pictures, &mut body)?,
        DecisionProtocol::OpenAi => {
            openai::encode(model, questions, &mut body)?;
            false
        }
    };
    if !picture && body.bytes.len() > MAX_BYTES {
        return Err(Unsent::Invalid);
    }
    Ok(Encoded {
        body: String::from_utf8(body.bytes).map_err(|_| Unsent::Invalid)?,
        picture,
    })
}

/// Whether `actual` can be the answer to a request for `requested`. A provider
/// may resolve a name to one of its versions, never to another model.
pub(crate) fn same_model(requested: &str, actual: &str) -> bool {
    let family = requested.strip_suffix("-latest").unwrap_or(requested);
    let Some(rest) = actual.strip_prefix(family) else {
        return false;
    };
    let version = |text: &str| {
        let digits = text.strip_prefix('v').unwrap_or(text);
        digits.starts_with(|c: char| c.is_ascii_digit())
            && digits
                .chars()
                .all(|c| c.is_ascii_digit() || matches!(c, '.' | '-'))
    };
    actual == requested || rest.strip_prefix('-').is_some_and(version)
}

pub(super) struct Decoded {
    pub response: JudgmentResponse,
    pub model: Option<String>,
    pub cost_usd: Option<String>,
}

/// Prose is never an answer. Every number comes from the provider's own typed
/// distribution. The bill counts even if an answer is unusable.
pub(super) fn decode(
    protocol: DecisionProtocol,
    bytes: &[u8],
    accepted: bool,
    model: &str,
    questions: &[JudgmentQuestion],
) -> Option<Decoded> {
    let mut body: Value = serde_json::from_slice(bytes).ok()?;
    // Some hosts wrap every answer of their API.
    if body["result"]["answers"].is_object() {
        body = body["result"].take();
    }
    let actual = body["model"].as_str().map(str::to_owned);
    let usage = &body["usage"];
    let mut tokens = match protocol {
        DecisionProtocol::SystemOne => Usage {
            input: usage["input_tokens"].as_u64(),
            ..Usage::default()
        },
        DecisionProtocol::OpenAi => openai::input(usage),
    };
    tokens.output = usage["output_tokens"].as_u64();
    let cost_usd = crate::lanes::decimal(&usage["cost"]);
    let cost = psys_outlets::budget::Charge::measured(&Usage::default(), None, cost_usd.as_deref());
    let counted = tokens.input.is_some() && tokens.output.is_some();
    let same = actual.as_ref().is_some_and(|name| same_model(model, name));
    let answers = (accepted && counted && same)
        .then(|| match protocol {
            DecisionProtocol::SystemOne => system_one::answers(&body["answers"], questions),
            DecisionProtocol::OpenAi => openai::answers(&body["answers"], questions),
        })
        .flatten();
    let known = usage.is_object();
    tokens.model = actual.clone();
    Some(Decoded {
        response: JudgmentResponse {
            answers: answers.ok_or(ProviderError::Transient),
            usage: known.then_some(JudgmentUsage {
                tokens,
                cost_micros: cost.cost_micros,
            }),
            provenance: Provenance::Dedicated,
        },
        model: actual,
        cost_usd,
    })
}

fn share(value: &Value) -> Option<f32> {
    // Rounding to `f32` could hide a number that is slightly out of range.
    let share = value.as_f64().filter(|share| (0.0..=1.0).contains(share));
    share.map(|share| share as f32)
}

/// An answer that does not fit its question makes the whole batch unusable.
fn fitting(question: &JudgmentQuestion, answer: Judgment) -> Option<(u64, Judgment)> {
    let fits = answer == Judgment::Refused || answer.confidence(&question.primitive).is_some();
    fits.then_some((question.id, answer))
}

#[cfg(test)]
#[test]
fn both_forms_send_a_shared_input_once_and_nothing_else_changes() {
    use psys_outlets::{At, Owner};
    let passage = "The red gate is locked. ".repeat(20);
    let question = |id: u64, inputs: &[&str]| JudgmentQuestion {
        id,
        scope: JudgmentScope {
            owner: Owner::new("a", "b", "c").unwrap(),
            visibility_scope: "x".into(),
            reference_timestamp: At(1),
            source_revision: 1,
            model_path: "m".into(),
            deadline: At(1),
        },
        prompt: format!("Axis {id}?"),
        inputs: inputs
            .iter()
            .map(|text| Input {
                label: "Passage",
                given: Given::Text((*text).into()),
            })
            .collect(),
        primitive: Primitive::Noul,
        min_confidence: 0.0,
        depends_on: None,
    };
    for (protocol, state, ask) in [
        (
            DecisionProtocol::SystemOne,
            "/state",
            "/questions/q1/instructions",
        ),
        (
            DecisionProtocol::OpenAi,
            "/input",
            "/questions/1/instructions",
        ),
    ] {
        let send = |questions: &[JudgmentQuestion]| -> Value {
            let Ok(sent) = encode(protocol, "m", questions, &[]) else {
                panic!("{protocol:?}")
            };
            serde_json::from_str(&sent.body).unwrap()
        };
        let text = |body: &Value, at| body.pointer(at).unwrap().as_str().unwrap().to_owned();
        let shared = send(&[question(1, &[&passage]), question(2, &[&passage])]);
        assert_eq!(shared.to_string().matches(&passage).count(), 1);
        assert!(text(&shared, state).ends_with(&format!("\n<input_1>: {passage:?}")));
        assert_eq!(text(&shared, ask), "Axis 2? Passage: <input_1>");
        // Nothing is shared here, so the request is the one of the whole words.
        let apart = [question(1, &["a"]), question(2, &[&passage])];
        let whole = apart.clone().map(|one| JudgmentQuestion {
            prompt: one.text(),
            inputs: vec![],
            ..one
        });
        assert_eq!(send(&apart), send(&whole));
        assert_eq!(text(&send(&apart), state), STATE);
    }
}

#[cfg(test)]
#[test]
fn only_a_version_of_the_same_model_may_answer() {
    for (requested, actual) in [
        ("Clef", "Clef"),
        ("jev-latest", "jev-1.16.0"),
        ("jev-1.16.0", "jev-1.16.0"),
        ("gemini-decision-2", "gemini-decision-2"),
        ("whiskers-latest", "whiskers-1.0.0"),
        ("gpt-6-luna", "gpt-6-luna-2026-11-02"),
        ("pplx-decider-flash", "pplx-decider-flash-v1.3"),
    ] {
        assert!(same_model(requested, actual), "{requested} {actual}");
    }
    for (requested, actual) in [
        ("pplx-decider", "pplx-decider-flash-v1.3"),
        ("jev-latest", "jev"),
        ("jev-latest", "jevelin-1.0"),
        ("gpt-6-luna", "gpt-6"),
        ("Clef", "clef"),
        ("jev-1.16.0", "jev-1.17.0"),
        ("jev-1.16.0", "gemini-decision-2"),
    ] {
        assert!(!same_model(requested, actual), "{requested} {actual}");
    }
}
