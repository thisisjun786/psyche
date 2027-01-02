// SPDX-License-Identifier: AGPL-3.0-only
//! Session records grow by appending. Only the store can erase withdrawn text.
use crate::{BoxFuture, Json, media::Attachment};
use psys_types::{At, FileRef, Owner, SourceRef};
use std::sync::Arc;

pub use psys_types::SessionKey;
/// The right to add to one session. Whoever opens it next raises the fence and this one is refused.
#[derive(Debug)]
pub struct Writer {
    key: SessionKey,
    fence: u64,
    doubtful_tail: Option<u64>,
    purge: Option<Arc<dyn Purge>>,
    files: Option<Arc<dyn Files>>,
}
impl PartialEq for Writer {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key
            && self.fence == other.fence
            && self.doubtful_tail == other.doubtful_tail
    }
}
impl Eq for Writer {}

/// The saved files, and what keeps them until their message is recorded.
pub type Stored = (Vec<FileRef>, Box<dyn Hold>);

/// A store-issued capability. The store checks the writer and sequence, applies
/// the confirmed withdrawals and returns the current journal after syncing.
/// Callers cannot supply replacement bytes or select a different directory.
/// A withdrawal marker that is added on the way is recorded at `at`.
pub trait Purge: std::fmt::Debug + Send + Sync {
    fn purge<'a>(
        &'a self,
        writer: &'a Writer,
        after: u64,
        fallen: &'a [SourceRef],
        at: At,
    ) -> BoxFuture<'a, Result<Vec<Json>, StoreError>>;
    /// The stored journal, if text was deleted from it since this writer last
    /// read it. Count and order are as before. A store without such a change
    /// answers `None`, and quickly, since every request asks.
    fn edited<'a>(
        &'a self,
        _writer: &'a Writer,
    ) -> BoxFuture<'a, Result<Option<Vec<Json>>, StoreError>> {
        Box::pin(async { Ok(None) })
    }
}
/// Originals of the files that came with messages. They stand beside the
/// journals of their owner and never in them. Only the store deletes one, when
/// no journal of the owner names it any more.
pub trait Files: std::fmt::Debug + Send + Sync {
    /// Save the originals. Until the returned hold goes, none is deleted.
    /// Commit it once the message that names them is recorded.
    fn put(&self, files: Vec<Attachment>) -> BoxFuture<'_, Result<Stored, StoreError>>;
    /// Save one original of any size, without holding it in memory. The same
    /// hold applies as for [`Files::put`].
    fn add<'a>(
        &'a self,
        name: &'a str,
        mime: &'a str,
        bytes: Box<dyn Pieces>,
    ) -> BoxFuture<'a, Result<Stored, StoreError>>;
    /// The unchanged original in Base64. `None` if it is gone or damaged.
    fn load<'a>(&'a self, file: &'a FileRef)
    -> BoxFuture<'a, Result<Option<Arc<str>>, StoreError>>;
    /// The original, piece by piece. `None` if it is gone. An error instead of
    /// the last piece means that it is damaged, and then no piece counts.
    fn open<'a>(
        &'a self,
        file: &'a FileRef,
    ) -> BoxFuture<'a, Result<Option<Box<dyn Pieces>>, StoreError>>;
}
/// Bytes on their way, in pieces that fit in memory.
pub trait Pieces: Send {
    /// `None` after the last piece.
    fn next(&mut self) -> BoxFuture<'_, std::io::Result<Option<Vec<u8>>>>;
}
/// One store for the originals of every owner. A store of sessions that was
/// given one keeps new originals there, and still reads those beside its
/// journals.
pub trait Library: std::fmt::Debug + Send + Sync {
    /// What this owner keeps, and nothing of anyone else.
    fn of(&self, owner: &Owner) -> Arc<dyn Files>;
    /// Let go of every original of this owner's conversations except `live`.
    /// It has to finish from any thread, so that a store without a runtime of
    /// its own can wait for it.
    fn keep<'a>(
        &'a self,
        owner: &'a Owner,
        live: Vec<String>,
    ) -> BoxFuture<'a, Result<(), StoreError>>;
}
/// Keeps new originals until their message is recorded. Without a commit the
/// store looks for orphans when a session of this owner opens next.
pub trait Hold: Send {
    fn commit(self: Box<Self>);
}
impl Writer {
    pub fn issue(key: SessionKey, fence: u64) -> Self {
        Self {
            key,
            fence,
            doubtful_tail: None,
            purge: None,
            files: None,
        }
    }
    pub fn with_purge(mut self, purge: Arc<dyn Purge>) -> Self {
        self.purge = Some(purge);
        self
    }
    /// Transfer erasure and originals to the token issued by a staging wrapper.
    pub fn take_token(&mut self) -> Self {
        Self {
            key: self.key.clone(),
            fence: self.fence,
            doubtful_tail: self.doubtful_tail,
            purge: self.purge.take(),
            files: self.files.take(),
        }
    }
    #[must_use]
    pub fn with_files(mut self, files: Arc<dyn Files>) -> Self {
        self.files = Some(files);
        self
    }
    /// `None` if this store has no place for originals.
    pub fn files(&self) -> Option<&Arc<dyn Files>> {
        self.files.as_ref()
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
