// SPDX-License-Identifier: AGPL-3.0-only
//! The originals of an open session: beside its journal, or in the library of
//! the host if it has one.
use super::{Journal, pool, unsure};
use crate::files::{Leaving, Vault, hash};
use psys_outlets::{
    BoxFuture,
    media::Attachment,
    store::{Files, Hold, Library, Pieces, StoreError, Stored},
};
use psys_types::{FileRef, Owner};
use std::{
    io,
    sync::{Arc, Mutex, Weak},
};

pub(super) struct Shelf(pub(super) Weak<Mutex<Journal>>);

impl std::fmt::Debug for Shelf {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Shelf")
    }
}

type Shared = Option<(Arc<dyn Library>, Owner)>;

/// The library can only forget an original after a sweep here, so the mark and
/// the lock of the folder keep it there as well.
struct Both(Box<dyn Hold>, Box<dyn Hold>);

impl Hold for Both {
    fn commit(self: Box<Self>) {
        self.0.commit();
        self.1.commit();
    }
}

impl Journal {
    /// The library of the host and whose part of it this session uses.
    fn library(&self) -> Shared {
        let library = self.directory.as_ref()?.library.clone()?;
        Some((library, self.key.as_ref()?.owner.clone()))
    }

    /// A message needs the writer, and so do its files.
    fn writes(&self) -> Result<(), StoreError> {
        match self.fence {
            Some(_) => Ok(()),
            None => Err(unsure("The session is not open for writing.")),
        }
    }
}

impl Shelf {
    fn journal(&self) -> Result<Arc<Mutex<Journal>>, StoreError> {
        self.0.upgrade().ok_or(StoreError::Taken)
    }

    /// A hold for files on their way to the library, and the library.
    async fn begin(&self) -> Result<Option<(Box<dyn Hold>, Arc<dyn Files>)>, StoreError> {
        pool::run(self.journal()?, |journal| {
            journal.writes()?;
            let Some((library, owner)) = journal.library() else {
                return Ok(None);
            };
            let hold: Box<dyn Hold> = Box::new(Vault::beside(&journal.path).keep()?);
            Ok(Some((hold, library.of(&owner))))
        })
        .await
    }
}

impl Files for Shelf {
    fn put(&self, files: Vec<Attachment>) -> BoxFuture<'_, Result<Stored, StoreError>> {
        Box::pin(async move {
            if let Some((hold, library)) = self.begin().await? {
                let (named, kept) = library.put(files).await?;
                return Ok((named, Box::new(Both(kept, hold)) as Box<dyn Hold>));
            }
            pool::run(self.journal()?, move |journal| {
                journal.writes()?;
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

    fn add<'a>(
        &'a self,
        name: &'a str,
        mime: &'a str,
        mut bytes: Box<dyn Pieces>,
    ) -> BoxFuture<'a, Result<Stored, StoreError>> {
        Box::pin(async move {
            if let Some((hold, library)) = self.begin().await? {
                let (named, kept) = library.add(name, mime, bytes).await?;
                return Ok((named, Box::new(Both(kept, hold)) as Box<dyn Hold>));
            }
            let (hold, mut arriving) = pool::run(self.journal()?, |journal| {
                journal.writes()?;
                let vault = Vault::beside(&journal.path);
                Ok((vault.keep()?, vault.arrive()?))
            })
            .await?;
            while let Some(piece) = bytes.next().await.map_err(unsure)? {
                arriving = pool::run(self.journal()?, move |_| {
                    arriving.write(&piece)?;
                    Ok(arriving)
                })
                .await?;
            }
            let (sha256, size) = pool::run(self.journal()?, move |journal| {
                Vault::beside(&journal.path).settle(arriving)
            })
            .await?;
            let file = FileRef {
                sha256,
                size,
                mime: mime.into(),
                name: name.into(),
            };
            Ok((vec![file], Box::new(hold) as Box<dyn Hold>))
        })
    }

    fn load<'a>(
        &'a self,
        file: &'a FileRef,
    ) -> BoxFuture<'a, Result<Option<Arc<str>>, StoreError>> {
        Box::pin(async move {
            let sha256 = file.sha256.clone();
            let (here, shared) = pool::run(self.journal()?, move |journal| {
                let text = Vault::beside(&journal.path).encoded(&sha256)?;
                Ok((text.map(Arc::from), journal.library()))
            })
            .await?;
            match shared {
                Some((library, owner)) if here.is_none() => library.of(&owner).load(file).await,
                _ => Ok(here),
            }
        })
    }

    fn open<'a>(
        &'a self,
        file: &'a FileRef,
    ) -> BoxFuture<'a, Result<Option<Box<dyn Pieces>>, StoreError>> {
        Box::pin(async move {
            let journal = self.journal()?;
            let wanted = file.clone();
            let (here, shared) = pool::run(journal, move |journal| {
                let vault = Vault::beside(&journal.path);
                let shared = journal.library();
                // Find out now whether the library has to stand in.
                if shared.is_some() && !vault.intact(&wanted.sha256).map_err(unsure)? {
                    return Ok((None, shared));
                }
                Ok((vault.leave(&wanted).map_err(unsure)?, shared))
            })
            .await?;
            if let Some(leaving) = here {
                let journal = self.0.clone();
                return Ok(Some(Box::new(Read {
                    journal,
                    leaving: Some(leaving),
                }) as Box<dyn Pieces>));
            }
            match shared {
                Some((library, owner)) => library.of(&owner).open(file).await,
                None => Ok(None),
            }
        })
    }
}

/// An original beside the journal, read on the threads for its files.
struct Read {
    journal: Weak<Mutex<Journal>>,
    leaving: Option<Leaving>,
}

impl Pieces for Read {
    fn next(&mut self) -> BoxFuture<'_, io::Result<Option<Vec<u8>>>> {
        Box::pin(async move {
            let closed = || io::Error::other("The session is closed.");
            let journal = self.journal.upgrade().ok_or_else(closed)?;
            // An error ends the reading for good.
            let mut leaving = self.leaving.take().ok_or_else(closed)?;
            let read = pool::run(journal, move |_| Ok((leaving.next(), leaving)));
            let (piece, leaving) = read
                .await
                .map_err(|error| io::Error::other(format!("{error:?}")))?;
            if piece.is_ok() {
                self.leaving = Some(leaving);
            }
            piece
        })
    }
}
