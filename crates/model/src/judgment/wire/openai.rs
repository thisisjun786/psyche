// SPDX-License-Identifier: AGPL-3.0-only
use super::{Body, STATE, Unsent, fitting, name, share};
use psys_outlets::judgment::*;
use psys_types::Usage;
use serde_json::{Value, json};

pub(super) fn encode(
    model: &str,
    questions: &[JudgmentQuestion],
    body: &mut Body,
) -> Result<(), Unsent> {
    let shared = SharedInputs::of(questions);
    let question = |(index, q): (usize, &JudgmentQuestion)| {
        let (name, instructions) = (name(index), shared.question(q));
        Ok(match &q.primitive {
            Primitive::Noul => {
                json!({"type":"predicate","name":name,"instructions":instructions})
            }
            Primitive::Choice { options } => {
                let choices: Vec<_> = options.iter().map(|o| json!({ "value": o })).collect();
                json!({"type":"choice","name":name,"instructions":instructions,"choices":choices})
            }
            Primitive::Score { grades } => {
                let levels: Vec<_> = grades
                    .iter()
                    .map(|grade| json!({ "label": grade.to_string() }))
                    .collect();
                json!({"type":"score","name":name,"instructions":instructions,"levels":levels})
            }
            Primitive::Box { .. } => return Err(Unsent::Unsupported),
        })
    };
    let rows: Result<Vec<_>, _> = questions.iter().enumerate().map(question).collect();
    let input = shared.inputs().unwrap_or_else(|| STATE.into());
    let request = json!({"model":model,"input":input,"questions":rows?});
    serde_json::to_writer(body, &request).map_err(|_| Unsent::Invalid)
}

/// The reported input includes the cached parts. The shared counts do not.
pub(super) fn input(usage: &Value) -> Usage {
    let details = &usage["input_tokens_details"];
    let (read, written) = (
        details["cached_tokens"].as_u64(),
        details["cache_write_tokens"].as_u64(),
    );
    let cached = read.unwrap_or(0).checked_add(written.unwrap_or(0));
    Usage {
        input: usage["input_tokens"]
            .as_u64()
            .zip(cached)
            .and_then(|(all, cached)| all.checked_sub(cached)),
        cache_read: read,
        cache_write: written,
        ..Usage::default()
    }
}

pub(super) fn answers(
    answers: &Value,
    questions: &[JudgmentQuestion],
) -> Option<Vec<(u64, Judgment)>> {
    let answers = answers.as_array()?;
    if answers.len() != questions.len() {
        return None;
    }
    let answer = |(index, question): (usize, &JudgmentQuestion)| {
        let name = name(index);
        let mut named = answers.iter().filter(|answer| answer["name"] == *name);
        let answer = named.next()?;
        if named.next().is_some() {
            return None;
        }
        fitting(question, read(&question.primitive, answer)?)
    };
    questions.iter().enumerate().map(answer).collect()
}

fn read(primitive: &Primitive, answer: &Value) -> Option<Judgment> {
    let kind = answer["type"].as_str()?;
    if kind == "refusal" {
        return Some(Judgment::Refused);
    }
    // Match by value. Nothing promises the order of the request.
    let ordered = |values: Vec<Value>| -> Option<Vec<f32>> {
        let shares = answer["probabilities"].as_array()?;
        if shares.len() != values.len() {
            return None;
        }
        let find = |value: Value| {
            let row = shares.iter().find(|row| row["value"] == value)?;
            share(&row["probability"])
        };
        values.into_iter().map(find).collect()
    };
    match primitive {
        Primitive::Noul if kind == "predicate" => Some(Judgment::Noul {
            yes: share(&answer["probability"])?,
        }),
        Primitive::Choice { options } if kind == "choice" => Some(Judgment::Choice {
            probabilities: ordered(options.iter().map(|o| json!(o)).collect())?,
        }),
        Primitive::Score { grades } if kind == "score" => Some(Judgment::Score {
            probabilities: ordered((0..grades.len()).map(|at| json!(at)).collect())?,
        }),
        _ => None,
    }
}
