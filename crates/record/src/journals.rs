// SPDX-License-Identifier: AGPL-3.0-only
//! Where the journals of many sessions are kept. [`crate::Sessions`] lists,
//! reads, forks and resumes them the same way over every implementation: the
//! folder of this crate needs no server, and `psys-session-journal-pg` keeps
//! them in PostgreSQL.
use psys_outlets::{
    BoxFuture, Store,
    store::{Library, Opened, StoreError, Writer},
};
use psys_types::{Json, Owner, SessionKey};
use std::{io, sync::Arc};

/// Tells one state of a journal from another without reading it.
pub type Edition = String;

/// Turns the lines of one journal into those of its copy.
pub type Copying = Box<dyn FnOnce(Vec<Json>) -> Result<Vec<Json>, StoreError> + Send>;

/// Picks the lines to replace, each by its sequence number.
pub type Editing = Box<dyn FnOnce(&[Json]) -> Result<Vec<(u64, Json)>, StoreError> + Send>;

/// One place for journals. Callers have checked the owner. Reading takes no
/// lock and returns whole batches only.
pub trait Journals: Send + Sync {
    /// The owner's sessions by name. An edition of `None` means that a further
    /// write could go unnoticed, so the journal has to be read again.
    fn list(&self, owner: &Owner) -> Result<Vec<(String, Option<Edition>)>, StoreError>;
    fn lines(&self, key: &SessionKey) -> Result<Vec<Json>, StoreError>;
    /// The first line alone. `None` for a journal without one.
    fn first(&self, key: &SessionKey) -> Result<Option<Json>, StoreError>;
    fn title(&self, key: &SessionKey) -> Result<Option<String>, StoreError>;
    /// Fails with `NotFound` without the session.
    fn set_title(&self, key: &SessionKey, title: &str) -> io::Result<()>;
    /// New originals of attached files go to `library` if there is one. Fails with
    /// `AlreadyExists` if the session is there.
    fn create(
        &self,
        key: &SessionKey,
        library: Option<&Arc<dyn Library>>,
    ) -> io::Result<SessionStore>;
    /// Fails with `NotFound` without the session.
    fn resume(
        &self,
        key: &SessionKey,
        library: Option<&Arc<dyn Library>>,
    ) -> io::Result<SessionStore>;
    /// Whether someone has the journal open for writing.
    fn held(&self, key: &SessionKey) -> io::Result<bool>;
    /// Publish a copy at once or not at all. No erasure of the original may
    /// come between reading it and publishing.
    fn fork<'a>(
        &'a self,
        from: &'a SessionKey,
        to: &'a SessionKey,
        copy: Copying,
    ) -> BoxFuture<'a, Result<(), StoreError>>;
    /// Replace single lines in place, all or none. Count and order stay, and a
    /// writer that is open goes on. Returns how many were replaced.
    fn edit(&self, key: &SessionKey, change: Editing) -> Result<usize, StoreError>;
}

/// One journal from [`crate::Sessions::create`] or [`crate::Sessions::resume`].
/// It holds the session for writing from the first open until it is dropped.
pub struct SessionStore(Arc<dyn Store>);

impl SessionStore {
    pub fn new(store: impl Store + 'static) -> Self {
        Self(Arc::new(store))
    }
}

impl Store for SessionStore {
    fn open(&self, key: SessionKey) -> BoxFuture<'_, Result<Opened, StoreError>> {
        self.0.open(key)
    }

    fn append<'a>(
        &'a self,
        writer: &'a mut Writer,
        after: u64,
        lines: &'a [Json],
    ) -> BoxFuture<'a, Result<u64, StoreError>> {
        self.0.append(writer, after, lines)
    }
}
