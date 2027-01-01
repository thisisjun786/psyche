// SPDX-License-Identifier: AGPL-3.0-only
//! The originals of an open session, which only its writer may add to.
use super::{Journal, pool, unsure};
use crate::{Originals, files::Vault};
use psys_outlets::{
    BoxFuture,
    media::Attachment,
    store::{Files, Pieces, StoreError, Stored},
};
use psys_types::FileRef;
use std::sync::{Arc, Mutex, Weak};

pub(super) struct Shelf(pub(super) Weak<Mutex<Journal>>);

impl std::fmt::Debug for Shelf {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Shelf")
    }
}

impl Shelf {
    async fn originals(&self, writes: bool) -> Result<Originals, StoreError> {
        let journal = self.0.upgrade().ok_or(StoreError::Taken)?;
        pool::run(journal, move |journal| {
            // A message needs the writer, and so do its files.
            if writes && journal.fence.is_none() {
                return Err(unsure("The session is not open for writing."));
            }
            let vault = match (&journal.directory, &journal.key) {
                (Some(db), Some(key)) => db.vault(&journal.path, &key.owner),
                _ => Vault::beside(&journal.path),
            };
            Ok(Originals::in_vault(vault))
        })
        .await
    }
}

impl Files for Shelf {
    fn put(&self, files: Vec<Attachment>) -> BoxFuture<'_, Result<Stored, StoreError>> {
        Box::pin(async move { self.originals(true).await?.put(files).await })
    }

    fn add<'a>(
        &'a self,
        name: &'a str,
        mime: &'a str,
        bytes: Box<dyn Pieces>,
    ) -> BoxFuture<'a, Result<Stored, StoreError>> {
        Box::pin(async move { self.originals(true).await?.add(name, mime, bytes).await })
    }

    fn load<'a>(
        &'a self,
        file: &'a FileRef,
    ) -> BoxFuture<'a, Result<Option<Arc<str>>, StoreError>> {
        Box::pin(async move { self.originals(false).await?.load(file).await })
    }

    fn open<'a>(
        &'a self,
        file: &'a FileRef,
    ) -> BoxFuture<'a, Result<Option<Box<dyn Pieces>>, StoreError>> {
        Box::pin(async move { self.originals(false).await?.open(file).await })
    }
}
