// SPDX-License-Identifier: AGPL-3.0-only
//! CPU inference over verified, explicitly provisioned models.
#![forbid(unsafe_code)]

mod cache;
mod catalog;
mod inference;
pub use cache::fetch;
use catalog::{Kind, lookup};
use inference::{Engine, Input};
use psys_cognition::mind::{
    ports::{Embed, Judge, PortError, Use},
    recall::Passage,
};
use psys_outlets::{BoxFuture, Cancel, Ranked, Rerank, rerank::ordered};
use std::{path::Path, sync::Arc};

const DIMS: usize = 384;
/// It reads Korean and English.
pub const DEFAULT_EMBED: &str = "exp-models/dragonkue-KoEn-E5-Tiny";
/// The default of earlier releases. A host can go on with its files until the
/// new ones are fetched. Vectors of the two are never compared.
pub const PREVIOUS_EMBED: &str = "sentence-transformers/all-MiniLM-L6-v2";
pub const DEFAULT_JUDGE: &str = "cross-encoder/ms-marco-MiniLM-L6-v2";

pub struct LocalEmbed(Arc<Engine>);
pub struct LocalJudge(Arc<Engine>);

impl LocalEmbed {
    /// Open a verified embedding model offline. Fails on missing or invalid files.
    pub fn open(cache: &Path, model: &str) -> Result<Self, Error> {
        let model = lookup(model)?;
        if model.kind == Kind::Judge {
            return Err(Error::Model);
        }
        Engine::open(cache, model).map(Self)
    }
}

impl Embed for LocalEmbed {
    fn name(&self) -> &str {
        self.0.model.id
    }

    fn dims(&self) -> usize {
        DIMS
    }

    fn embed<'a>(
        &'a self,
        texts: &'a [String],
        purpose: Use,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, PortError>> {
        Box::pin(self.0.run(Input::Text(purpose), texts, cancel))
    }
}

impl LocalJudge {
    /// Open a verified reranker offline. Fails on missing or invalid files.
    pub fn open(cache: &Path, model: &str) -> Result<Self, Error> {
        let model = lookup(model)?;
        if model.kind != Kind::Judge {
            return Err(Error::Model);
        }
        Engine::open(cache, model).map(Self)
    }
}

impl Judge for LocalJudge {
    fn score<'a>(
        &'a self,
        question: &'a str,
        texts: &'a [String],
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<f32>, PortError>> {
        Box::pin(async move {
            let rows = self
                .0
                .run(Input::Pair(question.into()), texts, cancel)
                .await?;
            Ok(rows.into_iter().flatten().collect())
        })
    }

    fn reads(&self, question: &str, passages: &[Passage]) -> bool {
        let mut texts = passages.iter().map(|passage| &*passage.text);
        !self.0.model.english || !foreign(question) && !texts.any(foreign)
    }
}

/// Whether a text has a letter that English and its names do not use, such as
/// one of Hangul. Accents, signs and emoji are fine.
fn foreign(text: &str) -> bool {
    let latin = |c| matches!(c, '\0'..='\u{24f}' | '\u{1e00}'..='\u{1eff}');
    text.chars().any(|c| c.is_alphabetic() && !latin(c))
}

#[test]
fn only_letters_of_another_script_are_foreign() {
    for text in ["Where is Zoë's café? 🍊 5 µm, 100 €", ""] {
        assert!(!foreign(text), "{text}");
    }
    for text in ["고양이", "the 고양이 sleeps", "ねこ", "кот", "猫"] {
        assert!(foreign(text), "{text}");
    }
}

impl Rerank for LocalJudge {
    fn name(&self) -> &str {
        self.0.model.id
    }

    fn cap(&self) -> usize {
        // Each document is a run of its own, so only time limits them.
        usize::MAX
    }

    fn rerank<'a>(
        &'a self,
        query: &'a str,
        documents: &'a [String],
        top: Option<usize>,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<Ranked>, PortError>> {
        Box::pin(async move {
            let scores = self.score(query, documents, cancel).await?;
            let places = scores.into_iter().enumerate();
            let places = places.map(|(index, score)| Ranked { index, score });
            let mut ranking = ordered(places.collect(), documents.len(), None)?;
            ranking.truncate(top.unwrap_or(documents.len()));
            Ok(ranking)
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("unknown model or wrong model role")]
    Model,
    #[error("cache I/O (provision models with fetch): {0}")]
    Io(#[from] std::io::Error),
    #[error("unexpected model bytes, expected SHA-256 {0}")]
    Digest(String),
    #[error("model download failed: {0}")]
    Download(#[from] ureq::Error),
    #[error("model initialization failed: {0}")]
    Init(String),
}
