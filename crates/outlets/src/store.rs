// SPDX-License-Identifier: AGPL-3.0-only
//! Session records grow by appending. Only the store can erase withdrawn text.
use crate::{BoxFuture, Json};
use psyche_types::SourceRef;
use std::sync::Arc;

pub use psyche_types::SessionKey;
/// The right to add to one session. Whoever opens it next raises the fence and this one is refused.
#[derive(Debug)]
pub struct Writer {
    key: SessionKey,
    fence: u64,
    doubtful_tail: Option<u64>,
    purge: Option<Arc<dyn Purge>>,
}
impl PartialEq for Writer {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key
            && self.fence == other.fence
            && self.doubtful_tail == other.doubtful_tail
    }
}
impl Eq for Writer {}

/// A store-issued capability. The store checks the writer and sequence, applies
/// the confirmed withdrawals and returns the current journal after syncing.
/// Callers cannot supply replacement bytes or select a different directory.
pub trait Purge: std::fmt::Debug + Send + Sync {
    fn purge<'a>(
        &'a self,
        writer: &'a Writer,
        after: u64,
        fallen: &'a [SourceRef],
    ) -> BoxFuture<'a, Result<Vec<Json>, StoreError>>;
}
impl Writer {
    pub fn issue(key: SessionKey, fence: u64) -> Self {
        Self {
            key,
            fence,
            doubtful_tail: None,
            purge: None,
        }
    }
    pub fn with_purge(mut self, purge: Arc<dyn Purge>) -> Self {
        self.purge = Some(purge);
        self
    }
    /// Transfer erasure to the token issued by a staging wrapper.
    pub fn take_token(&mut self) -> Self {
        Self {
            key: self.key.clone(),
            fence: self.fence,
            doubtful_tail: self.doubtful_tail,
            purge: self.purge.take(),
        }
    }
    pub fn purge(&self) -> Option<&dyn Purge> {
        self.purge.as_deref()
    }
    /// Store wrappers should forward the underlying writer's tail number.
    pub fn with_doubtful_tail(mut self, number: Option<u64>) -> Self {
        self.doubtful_tail = number;
        self
    }
    pub fn doubtful_tail(&self) -> Option<u64> {
        self.doubtful_tail
    }
    pub fn key(&self) -> &SessionKey {
        &self.key
    }
    pub fn fence(&self) -> u64 {
        self.fence
    }
}
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum StoreError {
    /// Another process holds the session, or took it over.
    Taken,
    /// It is not known whether the lines were written. Nothing goes on until the session is opened and read again.
    Unsure(String),
    /// A line that is not the last one cannot be read. Nothing is dropped and nothing is started.
    Damaged { seq: u64 },
    /// Written by a newer version. Left as it is.
    Newer { version: u32 },
}
/// What a host records beside accepted words, on the same line, so that a crash or a fork cannot part them.
/// The default records nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Arrival {
    /// Whether the run needs its world. An unfinished run that does cannot resume without one. `None` in journals
    /// from before this was recorded, where only a separate note names the dependency.
    pub world_required: Option<bool>,
    /// Whether a resident of that world took part in the exchange.
    pub world_exchange: bool,
}
pub struct Opened {
    pub writer: Writer,
    pub lines: Vec<Json>,
    /// The last line was cut off by a crash and was removed.
    pub torn: bool,
}
pub trait Store: Send + Sync {
    fn open<'a>(&'a self, key: SessionKey) -> BoxFuture<'a, Result<Opened, StoreError>>;
    /// All of the lines or none, on disk before it returns. `after` is the last known line: a mismatch is `Taken`.
    fn append<'a>(
        &'a self,
        writer: &'a mut Writer,
        after: u64,
        lines: &'a [Json],
    ) -> BoxFuture<'a, Result<u64, StoreError>>;
}
