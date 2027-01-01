// SPDX-License-Identifier: AGPL-3.0-only
//! CPU inference over verified, explicitly provisioned models.
#![forbid(unsafe_code)]

mod cache;
mod catalog;
mod inference;
pub use cache::fetch;
use catalog::{Kind, lookup};
use inference::{Engine, Input};
use psys_outlets::{BoxFuture, Cancel, Embed, PortError, Ranked, Rerank, Use, rerank::ordered};
use std::{path::Path, sync::Arc};

const DIMS: usize = 384;
/// It reads Korean and English.
pub const DEFAULT_EMBED: &str = "exp-models/dragonkue-KoEn-E5-Tiny";
/// The default of earlier releases. A host can go on with its files until the
/// new ones are fetched. Vectors of the two are never compared.
pub const PREVIOUS_EMBED: &str = "sentence-transformers/all-MiniLM-L6-v2";
/// It reads every script, so Korean memories are ordered as well.
pub const DEFAULT_JUDGE: &str = "hindsight-ai/hs-rerank-1";
/// The default of earlier releases, which reads English only. A host can go on
/// with its files until the new ones are fetched.
pub const PREVIOUS_JUDGE: &str = "cross-encoder/ms-marco-MiniLM-L6-v2";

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

    fn floor(&self) -> Option<f32> {
        self.0.model.floor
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

impl Rerank for LocalJudge {
    fn name(&self) -> &str {
        self.0.model.id
    }

    fn cap(&self) -> usize {
        // Each document is a run of its own, so only time limits them.
        usize::MAX
    }

    fn reads(&self, query: &str, documents: &[String]) -> bool {
        self.0.model.reads(query, documents)
    }

    fn floor(&self) -> Option<f32> {
        self.0.model.floor
    }

    fn rerank<'a>(
        &'a self,
        query: &'a str,
        documents: &'a [String],
        top: Option<usize>,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<Ranked>, PortError>> {
        Box::pin(async move {
            let pair = Input::Pair(query.into());
            let rows = self.0.run(pair, documents, cancel).await?;
            let places = rows.into_iter().flatten().enumerate();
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
