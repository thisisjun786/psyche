// SPDX-License-Identifier: AGPL-3.0-only
//! Tells the collection what the models of recall answered. No record has that
//! otherwise, and recall gets every answer as it came.
use crate::models::RecallModels;
use psys_cognition::mind::{
    ports::{Judge, PortError},
    recall::{Passage, Query, RecallScore},
};
use psys_kit::judgments::Witness;
use psys_outlets::{
    BoxFuture, Cancel,
    corpus::{Called, Module, Outcome, Reference, StepKind, Target},
    embed::{Embed, Space, Use},
    outlets::SourceRef,
};
use psys_types::SessionKey;
use serde_json::json;
use std::sync::Arc;

/// The model of this computer.
pub(crate) const LOCAL: &str = "local";

/// Who is told.
#[derive(Clone)]
pub(crate) struct Recall {
    pub witness: Arc<Witness>,
    /// The conversation that the questions are asked in.
    pub key: SessionKey,
}

impl Recall {
    /// The same models, each telling what it was asked. `embed` names the
    /// connection of the main one, and `local` that of the others.
    pub fn watch(
        &self,
        models: RecallModels,
        embed: Option<&'static str>,
        local: Option<&'static str>,
    ) -> RecallModels {
        let tell = |model, route| {
            let recall = self.clone();
            Arc::new(TellingEmbed {
                model,
                route,
                recall,
            }) as Arc<dyn Embed>
        };
        RecallModels {
            embed: models.embed.map(|model| tell(model, embed)),
            shadow: models.shadow.map(|model| tell(model, local)),
            judge: models.judge.map(|judge| {
                let recall = self.clone();
                let route = local;
                Arc::new(TellingJudge {
                    judge,
                    route,
                    recall,
                }) as _
            }),
        }
    }

    /// One order of `texts` for a question. `None` is a model that failed. The question is
    /// what the person said, so it is named and not copied: who deletes the line deletes it
    /// from every later export too.
    pub fn ranked<'a>(
        &self,
        called: Called,
        question: &str,
        texts: impl Iterator<Item = &'a str>,
        sources: &[SourceRef],
        scores: Option<&[Option<f32>]>,
    ) {
        let asked = [psys_corpus::journal::question(&self.key, question)];
        let query = self.witness.made_from(&asked).map(|asked| Reference {
            role: "query".into(),
            ..asked
        });
        let mut refs: Vec<_> = query.collect();
        refs.extend(texts.map(|text| Reference {
            role: "candidate".into(),
            target: Target::Text(text.into()),
        }));
        refs.extend(self.witness.made_from(sources));
        let outcome = match scores {
            Some(_) => Outcome::Done,
            None => Outcome::Failed,
        };
        let body = json!({"scores": scores, "asked_by": Module::Atropos.name()});
        let (module, kind) = (Module::Rhea, StepKind::Ranking);
        self.witness
            .tell((module, kind), called, outcome, &body, refs);
    }

    fn embedded(
        &self,
        called: Called,
        texts: &[String],
        purpose: Use,
        dims: usize,
        outcome: Outcome,
    ) {
        let chars: usize = texts.iter().map(|text| text.chars().count()).sum();
        let purpose = match purpose {
            Use::Stored => "stored",
            Use::Asked => "asked",
        };
        // The vectors can be made again, and the texts stand in the memory.
        let body = json!({
            "texts": texts.len(), "chars": chars, "purpose": purpose, "dims": dims,
            "asked_by": Module::Atropos.name(),
        });
        let (module, kind) = (Module::Rhea, StepKind::Embedding);
        self.witness
            .tell((module, kind), called, outcome, &body, Vec::new());
    }
}

struct TellingEmbed {
    model: Arc<dyn Embed>,
    route: Option<&'static str>,
    recall: Recall,
}

impl TellingEmbed {
    fn tell<T>(&self, texts: &[String], purpose: Use, answer: &Result<T, PortError>) {
        let called = Called::new(self.route, Some(self.model.name()));
        let outcome = match answer {
            Ok(_) => Outcome::Done,
            Err(_) => Outcome::Failed,
        };
        let dims = self.model.dims();
        self.recall.embedded(called, texts, purpose, dims, outcome);
    }
}

impl Embed for TellingEmbed {
    fn name(&self) -> &str {
        self.model.name()
    }

    fn dims(&self) -> usize {
        self.model.dims()
    }

    fn floor(&self) -> Option<f32> {
        self.model.floor()
    }

    fn space(&self) -> Space {
        self.model.space()
    }

    fn embed<'a>(
        &'a self,
        texts: &'a [String],
        purpose: Use,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, PortError>> {
        Box::pin(async move {
            let rows = self.model.embed(texts, purpose, cancel).await;
            self.tell(texts, purpose, &rows);
            rows
        })
    }

    fn embed_each<'a>(
        &'a self,
        texts: &'a [String],
        cancel: &'a Cancel,
        ready: &'a mut (dyn FnMut(usize, Vec<f32>) + Send),
    ) -> BoxFuture<'a, Result<(), PortError>> {
        Box::pin(async move {
            let done = self.model.embed_each(texts, cancel, ready).await;
            self.tell(texts, Use::Stored, &done);
            done
        })
    }
}

struct TellingJudge {
    judge: Arc<dyn Judge>,
    route: Option<&'static str>,
    recall: Recall,
}

impl TellingJudge {
    fn called(&self) -> Called {
        Called::new(self.route, self.judge.name())
    }
}

impl Judge for TellingJudge {
    fn name(&self) -> Option<&str> {
        self.judge.name()
    }

    fn score<'a>(
        &'a self,
        question: &'a str,
        texts: &'a [String],
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<f32>, PortError>> {
        Box::pin(async move {
            let scores = self.judge.score(question, texts, cancel).await;
            let told = scores.as_ref().ok();
            let told: Option<Vec<_>> = told.map(|all| all.iter().copied().map(Some).collect());
            let texts = texts.iter().map(String::as_str);
            self.recall
                .ranked(self.called(), question, texts, &[], told.as_deref());
            scores
        })
    }

    fn candidate_limit(&self) -> usize {
        self.judge.candidate_limit()
    }

    fn reads(&self, question: &str, passages: &[Passage]) -> bool {
        self.judge.reads(question, passages)
    }

    fn floor(&self) -> Option<f32> {
        self.judge.floor()
    }

    fn score_recall<'a>(
        &'a self,
        query: &'a Query<'_>,
        passages: &'a [Passage],
        sources: &'a [SourceRef],
    ) -> BoxFuture<'a, Result<Vec<RecallScore>, PortError>> {
        Box::pin(async move {
            let scores = self.judge.score_recall(query, passages, sources).await;
            let told = scores.as_ref().ok();
            let told: Option<Vec<_>> = told.map(|all| all.iter().map(|one| one.score).collect());
            let texts = passages.iter().map(|passage| &*passage.text);
            let called = self.called();
            self.recall
                .ranked(called, query.question, texts, sources, told.as_deref());
            scores
        })
    }
}
