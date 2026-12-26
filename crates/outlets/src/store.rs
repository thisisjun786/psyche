// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Where the record of a session is kept: lines that are only ever added.
use crate::{BoxFuture, Json};

pub use psyche_types::SessionKey;
/// The right to add to one session. Whoever opens it next raises the fence and this one is refused.
#[derive(Debug, PartialEq, Eq)]
pub struct Writer {
    key: SessionKey,
    fence: u64,
}
impl Writer {
    pub fn issue(key: SessionKey, fence: u64) -> Self {
        Self { key, fence }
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
