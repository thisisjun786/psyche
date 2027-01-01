// SPDX-License-Identifier: AGPL-3.0-only
//! The originals beside the journal of an open session.
use super::{Journal, pool, unsure};
use crate::files::{Vault, hash};
use psys_outlets::{
    BoxFuture,
    media::Attachment,
    store::{Files, Hold, StoreError},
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
    fn journal(&self) -> Result<Arc<Mutex<Journal>>, StoreError> {
        self.0.upgrade().ok_or(StoreError::Taken)
    }
}

impl Files for Shelf {
    fn put(
        &self,
        files: Vec<Attachment>,
    ) -> BoxFuture<'_, Result<(Vec<FileRef>, Box<dyn Hold>), StoreError>> {
        Box::pin(async move {
            pool::run(self.journal()?, move |journal| {
                // A message needs the writer, and so do its files.
                if journal.fence.is_none() {
                    return Err(unsure("The session is not open for writing."));
                }
                let mut named = Vec::new();
                let mut originals = Vec::new();
                for file in files {
                    let sha256 = hash(&file.bytes);
                    named.push(FileRef {
                        sha256: sha256.clone(),
                        size: file.bytes.len() as u64,
                        mime: file.mime,
                        name: file.name,
                    });
                    originals.push((sha256, file.bytes));
                }
                let hold = Vault::beside(&journal.path).put(&originals)?;
                Ok((named, hold))
            })
            .await
        })
    }

    fn load<'a>(
        &'a self,
        file: &'a FileRef,
    ) -> BoxFuture<'a, Result<Option<Arc<str>>, StoreError>> {
        Box::pin(async move {
            let file = file.clone();
            pool::run(self.journal()?, move |journal| {
                let text = Vault::beside(&journal.path).encoded(&file.sha256)?;
                Ok(text.map(Arc::from))
            })
            .await
        })
    }
}
