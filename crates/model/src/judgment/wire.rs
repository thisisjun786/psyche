// SPDX-License-Identifier: MIT
//! The gateway receives only the authorized prompt and typed alternatives.
//! Scope, filtering thresholds and local deadlines stay with the caller.
use psyche_outlets::judgment::*;
use psyche_types::Usage;
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, io::Write};

pub(super) const MAX_BYTES: usize = 1 << 20;

#[derive(Serialize)]
struct Request<'a> {
    model: &'a str,
    questions: Vec<Question<'a>>,
}

#[derive(Serialize)]
struct Question<'a> {
    id: u64,
    prompt: &'a str,
    #[serde(with = "WirePrimitive")]
    primitive: &'a Primitive,
}

#[derive(Serialize)]
#[serde(remote = "Primitive", rename_all = "snake_case")]
enum WirePrimitive {
    Choice { options: Vec<String> },
    Noul,
    Score { grades: Vec<i32> },
    Box { images: Vec<String> },
}

#[derive(Deserialize)]
#[serde(remote = "Judgment", rename_all = "snake_case", deny_unknown_fields)]
enum WireJudgment {
    Choice {
        probabilities: Vec<f32>,
    },
    Noul {
        yes: f32,
    },
    Score {
        probabilities: Vec<f32>,
    },
    Box {
        image_index: usize,
        bounds: [f32; 4],
        confidence: f32,
    },
}

pub(super) struct Body(pub Vec<u8>);

impl Write for Body {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > MAX_BYTES - self.0.len() {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub(super) fn encode(model: &str, questions: &[JudgmentQuestion]) -> Option<Vec<u8>> {
    let request = Request {
        model,
        questions: questions
            .iter()
            .map(|q| Question {
                id: q.id,
                prompt: &q.prompt,
                primitive: &q.primitive,
            })
            .collect(),
    };
    let mut body = Body(Vec::new());
    serde_json::to_writer(&mut body, &request).ok()?;
    // Bound the serialized inputs before cloning them for the shared validator.
    JudgmentBatchRequest {
        questions: questions.to_vec(),
    }
    .validate()
    .ok()?;
    Some(body.0)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    id: u64,
    #[serde(with = "WireJudgment")]
    answer: Judgment,
    usage: Counts,
}

#[derive(Deserialize)]
struct Counts<T = u64> {
    input: Option<T>,
    cache_read: Option<T>,
    cache_write: Option<T>,
    output: Option<T>,
    cost_micros: Option<T>,
}

impl Counts {
    fn reconciles(&self, rows: &[Row]) -> bool {
        let matches = |field: fn(&Counts) -> Option<u64>| {
            let mut values = rows.iter().map(|row| field(&row.usage));
            match field(self) {
                None => values.all(|v| v.is_none()),
                Some(total) => {
                    values.try_fold(0u64, |sum, value| sum.checked_add(value?)) == Some(total)
                }
            }
        };
        self.input.is_some()
            && self.output.is_some()
            && matches(|c| c.input)
            && matches(|c| c.cache_read)
            && matches(|c| c.cache_write)
            && matches(|c| c.output)
            && matches(|c| c.cost_micros)
    }

    fn receipt(self, model: Option<String>) -> JudgmentUsage {
        JudgmentUsage {
            tokens: Usage {
                input: self.input,
                output: self.output,
                cache_read: self.cache_read,
                cache_write: self.cache_write,
                model,
                account: None,
            },
            cost_micros: self.cost_micros,
        }
    }
}

#[derive(Deserialize)]
struct Envelope<'a> {
    model: Option<String>,
    usage: Counts,
    #[serde(borrow)]
    results: Option<&'a serde_json::value::RawValue>,
}

fn reconcile(
    questions: &[JudgmentQuestion],
    envelope: &Envelope<'_>,
) -> Option<Vec<(u64, Judgment)>> {
    let rows: Vec<Row> = serde_json::from_str(envelope.results?.get()).ok()?;
    if rows.len() != questions.len() || !envelope.usage.reconciles(&rows) {
        return None;
    }
    let mut by_id: HashMap<_, _> = rows.into_iter().map(|row| (row.id, row.answer)).collect();
    questions
        .iter()
        .map(|q| {
            let answer = by_id.remove(&q.id)?;
            answer.confidence(&q.primitive)?;
            Some((q.id, answer))
        })
        .collect()
}

pub(super) fn decode(
    bytes: &[u8],
    success: bool,
    model: &str,
    questions: &[JudgmentQuestion],
) -> Option<JudgmentResponse> {
    // Decode the receipt before the answers, including on billed HTTP errors.
    let Ok(envelope) = serde_json::from_slice::<Envelope<'_>>(bytes) else {
        // A malformed counter invalidates advice, but the other counters
        // remain billable. Never recover answers from a malformed envelope.
        #[derive(Deserialize)]
        struct Bill {
            usage: Counts<serde_json::Value>,
        }
        let bill: Bill = serde_json::from_slice(bytes).ok()?;
        let known = |v: serde_json::Value| v.as_u64();
        let usage = Counts {
            input: bill.usage.input.and_then(known),
            cache_read: bill.usage.cache_read.and_then(known),
            cache_write: bill.usage.cache_write.and_then(known),
            output: bill.usage.output.and_then(known),
            cost_micros: bill.usage.cost_micros.and_then(known),
        };
        return Some(JudgmentResponse {
            answers: Err(ProviderError::Transient),
            usage: Some(usage.receipt(None)),
        });
    };
    let matched = envelope.model.as_deref() == Some(model);
    let answers = if success && matched {
        reconcile(questions, &envelope)
    } else {
        None
    };
    Some(JudgmentResponse {
        answers: answers.ok_or(ProviderError::Transient),
        usage: Some(envelope.usage.receipt(envelope.model.filter(|_| matched))),
    })
}
