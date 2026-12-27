// SPDX-License-Identifier: MIT
use super::{Engine, Seat};
use crate::mind::{
    claim::{Moment, Ref},
    recall::MemoryView,
    thought::{Material, Offer, Question, Thought},
};
use psyche_outlets::{
    At, BoxFuture, Json, Owner,
    commit::Unsure,
    outlets::SourceRef,
    past::{By, Line, Past, Stretch, What},
    run::Private,
};
use serde_json::{Value, json};
use std::sync::Arc;

pub(super) struct Talk(pub(super) Stretch);

impl Past for Talk {
    fn ended<'a>(&'a self, _: &'a Owner) -> BoxFuture<'a, Result<Vec<(SourceRef, At)>, Unsure>> {
        Box::pin(async move { Ok(vec![(self.0.source.clone(), At(10))]) })
    }

    fn stretch<'a>(
        &'a self,
        _: &'a Owner,
        source: &'a SourceRef,
    ) -> BoxFuture<'a, Result<Option<Stretch>, Unsure>> {
        Box::pin(async move { Ok((source == &self.0.source).then(|| self.0.clone())) })
    }
}

pub(super) fn engine(seat: Arc<Seat>) -> Engine {
    let source = |id: &str| SourceRef {
        id: id.into(),
        revision: 1,
    };
    let lines = [
        ("home", "I live in Oslo."),
        ("pets", "I have two cats."),
        ("bye", "Bye!"),
    ]
    .map(|(id, text)| Line {
        of: None,
        utc_offset_min: None,
        source: source(id),
        at: At(5),
        what: What::Said {
            by: By::Person,
            text: text.into(),
        },
    });
    let past = Talk(Stretch {
        source: source("talk"),
        session: "session".into(),
        lines: lines.into(),
    });
    Engine::new(
        seat,
        Arc::new(past),
        Arc::new(MemoryView::default()),
        "fixture".into(),
    )
    .with_thought(Arc::new(Summary))
}

pub(super) fn answer(run: &Private) -> Json {
    let input: Value = serde_json::from_str(&run.input).unwrap();
    let reply = match run.label.as_str() {
        "form_draw" => {
            let claim = |i: usize, text: &str| {
                let row = &input["new"][i];
                json!({"line": row["line"], "quote":row["text"], "text":text,
                    "holder":row["speaker"],"kind":"fact","origin":null,"about":[],
                    "relation":null,"from":null,"through":null,"always":false})
            };
            // The numeral doesn't occur verbatim, so only this claim needs a check.
            json!({"claims":[claim(0,"I live in Oslo."),claim(1,"I have 2 cats.")]})
        }
        "form_check" => json!({"verdicts":[{"number":1,"verdict":"supported"}]}),
        "moirai_summary" => {
            json!({"text":format!("Nia says: {}", input["text"].as_str().unwrap())})
        }
        label => panic!("unexpected request {label}"),
    };
    Json(reply.to_string())
}

// Two questions on the same material expose a replay of the first one
// before the empty turn has advanced the thought's cursor.
struct Summary;

impl Thought for Summary {
    fn name(&self) -> &str {
        "summary"
    }

    fn ask(&self, material: &Material, _: Moment) -> Vec<Question> {
        material.fresh.iter().map(|row| Question {
            key:row.seq.to_string(),
            instructions:"Attribute this statement.".into(),
            input:json!({"text":row.claim.text}).to_string(),
            schema:Json(json!({"type":"object","properties":{"text":{"type":"string"}},"required":["text"]}).to_string())
        }).collect()
    }

    fn read(
        &self,
        material: &Material,
        question: &Question,
        answer: &Json,
        now: Moment,
    ) -> Result<Offer, String> {
        let row = material
            .fresh
            .iter()
            .find(|r| r.seq.to_string() == question.key)
            .unwrap();
        let reply: Value = serde_json::from_str(&answer.0).unwrap();
        let mut claim = row.claim.clone();
        claim.text = reply["text"].as_str().unwrap().into();
        claim.learned_at = now;
        claim.derived_from = vec![Ref {
            id: format!("record:{}", row.seq),
            revision: 1,
        }];
        Ok(Offer {
            claims: vec![claim],
            ..Offer::default()
        })
    }
}
