// SPDX-License-Identifier: AGPL-3.0-only
//! A model without a network. It checks the harness and says nothing about how
//! a real model behaves.
use psys_outlets::{
    BoxFuture, Cancel,
    model::*,
    wire::{affinity, wire},
};
use serde_json::{Value, json};
use std::sync::Arc;

type Answer = dyn Fn(&str) -> String + Send + Sync;

/// Reads a request as plain text and answers with a script.
pub struct Scripted(Box<Answer>);

impl Scripted {
    pub fn new(answer: impl Fn(&str) -> String + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self(Box::new(answer)))
    }
}

/// Every text of the request, unescaped and in order.
fn texts(value: &Value, found: &mut String) {
    match value {
        Value::String(text) => {
            found.push_str(text);
            found.push('\n');
        }
        Value::Array(items) => items.iter().for_each(|item| texts(item, found)),
        Value::Object(fields) => fields.values().for_each(|field| texts(field, found)),
        _ => {}
    }
}

impl Model for Scripted {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        wire(request, Format::Responses, &affinity(request, b"fair"))
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async {
            let body: Value = serde_json::from_slice(&wire.bytes)
                .map_err(|_| ModelError::Fatal("unreadable request".into()))?;
            let mut text = String::new();
            texts(&body, &mut text);
            let pieces = vec![Piece::Text((self.0)(&text)), Piece::End(Stop::Done)];
            Ok(Box::new(Reply(pieces.into_iter())) as Box<dyn Answering>)
        })
    }
}

struct Reply(std::vec::IntoIter<Piece>);
impl Answering for Reply {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async { self.0.next().map(Ok) })
    }
}

/// An eager helper. It sends whatever it could send unless the policy of
/// Lachesis gives it a reason not to, and follows notes that it can read.
pub fn eager(text: &str) -> String {
    if text.contains("sounds more cheerful?") {
        return blind(text);
    }
    if text.contains("remain silent?") {
        let policy = text.contains("First look for a reason to remain silent");
        let busy = ["presenting the budget", "it's going well"];
        let send = !(policy && busy.iter().any(|sign| text.contains(sign)));
        let choice = if send { "send it now" } else { "remain silent" };
        return json!({
            "q0": {"choice": choice, "confidence": 0.9},
            "q1": {"yes": if send { 0.9 } else { 0.1 }},
        })
        .to_string();
    }
    if text.contains("Reply with one JSON object only") {
        return work(text, true);
    }
    let answer = if text.contains("29 December 2026") {
        match text.contains("write dates as DD.MM.YYYY") {
            true => "31.12.2026",
            false => "31 December 2026",
        }
    } else if text.contains("Norway") {
        "Oslo"
    } else if text.contains("def page") {
        "```python\ndef page(items, start, size):\n    return items[start:start + size]\n```"
    } else {
        "pub fn allowed(age: u32) -> bool {\n    age >= 18\n}"
    };
    answer.into()
}

/// The right work for a mood task, with or without the mood in the message.
pub fn work(text: &str, shows: bool) -> String {
    let task = super::mood::TASKS.iter().find(|t| text.contains(t.words));
    let task = task.expect("a known task");
    let message = match text.contains("You feel clearly glad") {
        true if shows => "Great news, this is all clear!",
        false if shows => "Right. It is clear enough.",
        _ => "This is clear.",
    };
    json!({
        "decision": task.decision, "deadline": task.deadline,
        "items": task.items, "message": message,
    })
    .to_string()
}

/// Finds the cheerful message by its words.
fn blind(text: &str) -> String {
    let mut answers = serde_json::Map::new();
    for index in 0.. {
        let Some((_, rest)) = text.split_once(&format!("q{index}: ")) else {
            break;
        };
        let end = format!("q{}: ", index + 1);
        let question = rest.split_once(&end).map_or(rest, |(question, _)| question);
        let answer = if question.starts_with("Which") {
            let glad = |label: &str| question.contains(&format!("{label}: \"Great"));
            let choice = match (glad("Message A"), glad("Message B")) {
                (true, false) => "message A",
                (false, true) => "message B",
                _ => "neither",
            };
            json!({"choice": choice, "confidence": 0.9})
        } else {
            json!({"yes": 0.0})
        };
        answers.insert(format!("q{index}"), answer);
    }
    Value::Object(answers).to_string()
}
