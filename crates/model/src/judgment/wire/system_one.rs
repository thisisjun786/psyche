// SPDX-License-Identifier: AGPL-3.0-only
use super::{Body, STATE, Unsent, fitting, name, share};
use psys_outlets::judgment::*;
use serde::{Serialize, Serializer, ser::SerializeMap};
use serde_json::Value;

/// Stands for the picture in every text, as the protocol asks.
const PICTURE: &str = "{{image}}";

#[derive(Serialize)]
struct Request<'a> {
    model: &'a str,
    state: &'a str,
    questions: Questions<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    assets: Option<Assets<'a>>,
}

#[derive(Serialize)]
struct Assets<'a> {
    #[serde(rename = "{{image}}")]
    image: Asset<'a>,
}

#[derive(Serialize)]
struct Asset<'a> {
    r#type: &'static str,
    format: &'a str,
    data_base64: &'a str,
}

struct Questions<'a>(&'a [JudgmentQuestion], &'a SharedInputs<'a>);

impl Serialize for Questions<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (index, question) in self.0.iter().enumerate() {
            map.serialize_entry(&name(index), &Question::of(question, self.1))?;
        }
        map.end()
    }
}

#[derive(Serialize)]
struct Question<'a> {
    r#type: &'static str,
    instructions: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    criteria: Option<Criteria<'a>>,
}

enum Criteria<'a> {
    /// Kept in the caller's order, because a model reads them in order.
    Options(&'a [String]),
    /// Their positions are the scores.
    Grades(&'a [i32]),
}

impl Serialize for Criteria<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Options(options) => {
                serializer.collect_map(options.iter().map(|option| (option, ())))
            }
            Self::Grades(grades) => serializer.collect_seq(grades.iter().map(i32::to_string)),
        }
    }
}

impl<'a> Question<'a> {
    fn of(question: &'a JudgmentQuestion, shared: &SharedInputs<'_>) -> Self {
        let mut instructions = shared.question(question);
        let (r#type, criteria) = match &question.primitive {
            Primitive::Noul => ("noul", None),
            Primitive::Choice { options } => ("choice", Some(Criteria::Options(options))),
            Primitive::Score { grades } => ("score", Some(Criteria::Grades(grades))),
            Primitive::Box { images } => {
                for image in images {
                    instructions = instructions.replace(image, PICTURE);
                }
                ("box", None)
            }
        };
        Self {
            r#type,
            instructions,
            criteria,
        }
    }
}

/// The format and data of a picture that travels in the request.
pub(crate) fn picture(reference: &str) -> Option<(&str, &str)> {
    reference
        .strip_prefix("data:image/")?
        .split_once(";base64,")
}

/// Returns whether the request carries a picture.
pub(super) fn encode(
    model: &str,
    questions: &[JudgmentQuestion],
    pictures: &[&str],
    body: &mut Body,
) -> Result<bool, Unsent> {
    let mut images = questions.iter().filter_map(|q| match &q.primitive {
        Primitive::Box { images } => Some(images),
        _ => None,
    });
    let image = match images.next() {
        None => None,
        // One request is about one picture, so an answer names no other.
        Some(first) if first.len() == 1 && images.all(|other| other == first) => {
            let (kind, data) = picture(&first[0])
                .filter(|(kind, _)| pictures.contains(kind))
                .ok_or(Unsent::Unsupported)?;
            Some(Asset {
                r#type: "image",
                format: kind,
                data_base64: data,
            })
        }
        Some(_) => return Err(Unsent::Unsupported),
    };
    let pictured = image.is_some();
    let shared = SharedInputs::of(questions);
    let state = match (shared.inputs(), pictured) {
        (None, false) => STATE.into(),
        (None, true) => PICTURE.into(),
        (Some(inputs), false) => inputs,
        (Some(inputs), true) => format!("{PICTURE}\n{inputs}"),
    };
    let request = Request {
        model,
        state: &state,
        questions: Questions(questions, &shared),
        assets: image.map(|image| Assets { image }),
    };
    serde_json::to_writer(body, &request).map_err(|_| Unsent::Invalid)?;
    Ok(pictured)
}

pub(super) fn answers(
    answers: &Value,
    questions: &[JudgmentQuestion],
) -> Option<Vec<(u64, Judgment)>> {
    let answers = answers.as_object()?;
    if answers.len() != questions.len() {
        return None;
    }
    let answer = |(index, question): (usize, &JudgmentQuestion)| {
        fitting(
            question,
            read(&question.primitive, answers.get(&name(index))?)?,
        )
    };
    questions.iter().enumerate().map(answer).collect()
}

fn read(primitive: &Primitive, answer: &Value) -> Option<Judgment> {
    let kind = answer["type"].as_str()?;
    if kind == "refusal" {
        return Some(Judgment::Refused);
    }
    let shares = answer["probabilities"].as_object();
    match primitive {
        Primitive::Noul if kind == "noul" => Some(Judgment::Noul {
            yes: share(&answer["noul"])?,
        }),
        Primitive::Choice { options } if kind == "choice" => {
            let shares = shares.filter(|shares| shares.len() == options.len())?;
            let ordered = options.iter().map(|option| share(shares.get(option)?));
            Some(Judgment::Choice {
                probabilities: ordered.collect::<Option<_>>()?,
            })
        }
        Primitive::Score { grades } if kind == "score" => {
            let shares = shares.filter(|shares| shares.len() == grades.len())?;
            let ordered = (0..grades.len()).map(|at| share(shares.get(&at.to_string())?));
            Some(Judgment::Score {
                probabilities: ordered.collect::<Option<_>>()?,
            })
        }
        Primitive::Box { .. } if kind == "box" => {
            let edge = |name: &str| share(&answer["box"][name]);
            Some(Judgment::Box {
                image_index: 0,
                bounds: [edge("left")?, edge("top")?, edge("right")?, edge("bottom")?],
                // A model without one gives no reason to trust the box.
                confidence: match &answer["confidence"] {
                    Value::Null => 0.0,
                    stated => share(stated)?,
                },
            })
        }
        _ => None,
    }
}
