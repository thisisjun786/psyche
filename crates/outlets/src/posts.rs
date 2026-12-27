// SPDX-License-Identifier: MIT
//! What the person writes for everyone in a made-up world to read.
use crate::{At, BoxFuture};
use psyche_types::SourceRef;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Post {
    /// The number shown to the person. It stays the same after a restart.
    pub id: u64,
    /// When it was written down, which the caller cannot choose.
    pub at: At,
    pub text: String,
    /// What an engine cites when it uses the text.
    pub source: SourceRef,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PostError {
    /// Someone else is writing. Nothing was written, so the call can be repeated.
    Busy,
    /// No such number, or not something the person wrote.
    Missing,
    /// It is not known whether it was written. Look at `posts` before posting
    /// again, or the same text may appear twice. A withdrawal can be repeated.
    Unsure(String),
}

/// One handle is one timeline.
pub trait Posts: Send + Sync {
    /// On disk before it returns.
    fn post(&self, text: String) -> BoxFuture<'_, Result<Post, PostError>>;
    /// Taking back what is already taken back succeeds.
    fn withdraw(&self, id: u64) -> BoxFuture<'_, Result<(), PostError>>;
    /// Oldest first, without those taken back.
    fn posts(&self) -> BoxFuture<'_, Result<Vec<Post>, PostError>>;
}
