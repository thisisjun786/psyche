// SPDX-License-Identifier: AGPL-3.0-only
//! The large-file store of Mnemosyne as the library of every conversation.
use base64::{engine::general_purpose::STANDARD, write::EncoderStringWriter};
use futures_util::stream;
use psys_outlets::{
    BoxFuture,
    media::Attachment,
    store::{Files, Hold, Library, Pieces, StoreError, Stored},
};
use psys_storage::large_files::{
    Reading, Sha256, StoreError as BytesError,
    catalog::{About, Catalog, CatalogError, Holder, Kind, pieces},
};
use psys_types::{FileRef, Owner};
use std::{
    io::{self, Write as _},
    sync::Arc,
};
use tokio::runtime::Handle;

/// One connection for the originals of every owner. Work runs on the runtime
/// that made this, so that any thread can wait for it.
#[derive(Clone, Debug)]
pub struct Originals {
    catalog: Arc<Catalog>,
    /// Names the session folder in the catalog.
    journal: Arc<str>,
    runtime: Handle,
}

/// What one owner keeps.
#[derive(Clone, Debug)]
struct Own {
    originals: Originals,
    /// Names the owner in the catalog, with the same text for the same owner.
    owner: String,
}

/// The row is there already, and only a sweep of the conversations removes it.
struct Recorded;

impl Hold for Recorded {
    fn commit(self: Box<Self>) {}
}

fn unsure(error: &CatalogError) -> StoreError {
    StoreError::Unsure(error.to_string())
}

/// The parts of an owner in a form that two owners never share and the catalog
/// has room for.
#[must_use]
pub fn owner_key(owner: &Owner) -> String {
    let parts = [owner.product(), owner.person(), owner.agent()];
    psys_storage::large_files::name_of(&parts)
}

fn conversations<'a>(journal: &'a str, owner: &'a str) -> Holder<'a> {
    Holder {
        kind: Kind::Conversation,
        owner,
        // All conversations of an owner in one session folder share their originals, as forks do. Another folder on
        // the same database knows nothing of them and lets go only of its own.
        id: journal,
    }
}

impl Originals {
    /// `journal` is the identity of the session folder, the same at every opening.
    ///
    /// # Panics
    /// Outside of a Tokio runtime.
    #[must_use]
    pub fn new(catalog: Arc<Catalog>, journal: &str) -> Self {
        Self {
            catalog,
            journal: journal.into(),
            runtime: Handle::current(),
        }
    }

    #[must_use]
    pub fn catalog(&self) -> &Arc<Catalog> {
        &self.catalog
    }

    async fn run<T: Send + 'static>(
        &self,
        work: impl Future<Output = Result<T, StoreError>> + Send + 'static,
    ) -> Result<T, StoreError> {
        let done = self.runtime.spawn(work).await;
        done.unwrap_or_else(|_| Err(StoreError::Unsure("The large-file store stopped.".into())))
    }
}

impl Library for Originals {
    fn of(&self, owner: &Owner) -> Arc<dyn Files> {
        Arc::new(Own {
            originals: self.clone(),
            owner: owner_key(owner),
        })
    }

    fn keep<'a>(
        &'a self,
        owner: &'a Owner,
        live: Vec<String>,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        let (catalog, owner) = (Arc::clone(&self.catalog), owner_key(owner));
        let journal = Arc::clone(&self.journal);
        Box::pin(self.run(async move {
            // A saved tail can hold other digests than those of files.
            let live: Vec<Sha256> = live.iter().filter_map(|hash| hash.parse().ok()).collect();
            let kept = catalog.keep(conversations(&journal, &owner), &live).await;
            kept.map_err(|error| unsure(&error))?;
            catalog
                .finish_browser(&journal, &owner)
                .await
                .map_err(|error| unsure(&error))
        }))
    }
}

impl Own {
    /// `None` for a file that is not there or not this owner's.
    fn found(read: Result<Reading, CatalogError>) -> Result<Option<Reading>, StoreError> {
        match read {
            Ok(reading) => Ok(Some(reading)),
            Err(
                CatalogError::NotHeld(_)
                | CatalogError::Bytes(BytesError::Missing(_) | BytesError::Differs(_)),
            ) => Ok(None),
            Err(error) => Err(unsure(&error)),
        }
    }

    async fn reading(self, file: FileRef) -> Result<Option<Reading>, StoreError> {
        let Ok(sha256) = file.sha256.parse::<Sha256>() else {
            return Ok(None);
        };
        Self::found(self.originals.catalog.read(&self.owner, &sha256).await)
    }

    async fn save(
        &self,
        name: &str,
        mime: &str,
        bytes: &mut (impl futures_util::Stream<Item = io::Result<Vec<u8>>> + Unpin),
    ) -> Result<FileRef, StoreError> {
        let about = About { mime, name };
        let added = self.originals.catalog.add(
            conversations(&self.originals.journal, &self.owner),
            about,
            bytes,
        );
        let (sha256, size) = added.await.map_err(|error| unsure(&error))?;
        Ok(FileRef {
            sha256: sha256.to_string(),
            size,
            mime: mime.into(),
            name: name.into(),
        })
    }
}

impl Files for Own {
    fn put(&self, files: Vec<Attachment>) -> BoxFuture<'_, Result<Stored, StoreError>> {
        let own = self.clone();
        Box::pin(self.originals.run(async move {
            let mut named = Vec::new();
            for Attachment { name, mime, bytes } in files {
                named.push(own.save(&name, &mime, &mut pieces(bytes)).await?);
            }
            Ok((named, Box::new(Recorded) as Box<dyn Hold>))
        }))
    }

    fn add<'a>(
        &'a self,
        name: &'a str,
        mime: &'a str,
        bytes: Box<dyn Pieces>,
    ) -> BoxFuture<'a, Result<Stored, StoreError>> {
        let (own, name, mime) = (self.clone(), name.to_owned(), mime.to_owned());
        Box::pin(self.originals.run(async move {
            let bytes = stream::try_unfold(bytes, |mut bytes| async {
                Ok(bytes.next().await?.map(|piece| (piece, bytes)))
            });
            let file = own.save(&name, &mime, &mut Box::pin(bytes)).await?;
            Ok((vec![file], Box::new(Recorded) as Box<dyn Hold>))
        }))
    }

    fn load<'a>(
        &'a self,
        file: &'a FileRef,
    ) -> BoxFuture<'a, Result<Option<Arc<str>>, StoreError>> {
        let (own, file) = (self.clone(), file.clone());
        Box::pin(self.originals.run(async move {
            let Some(mut reading) = own.reading(file).await? else {
                return Ok(None);
            };
            // A model takes Base64. Encode while reading, so that only the
            // text is in memory.
            let size = usize::try_from(reading.size()).unwrap_or(0);
            let text = String::with_capacity(size.div_ceil(3) * 4);
            let mut text = EncoderStringWriter::from_consumer(text, &STANDARD);
            loop {
                match reading.next().await {
                    Ok(Some(piece)) => text
                        .write_all(&piece)
                        .map_err(|error| StoreError::Unsure(error.to_string()))?,
                    Ok(None) => return Ok(Some(text.into_inner().into())),
                    Err(BytesError::Store(error)) => {
                        return Err(StoreError::Unsure(error.to_string()));
                    }
                    Err(_) => return Ok(None),
                }
            }
        }))
    }

    fn open<'a>(
        &'a self,
        file: &'a FileRef,
    ) -> BoxFuture<'a, Result<Option<Box<dyn Pieces>>, StoreError>> {
        let (own, file) = (self.clone(), file.clone());
        let runtime = self.originals.runtime.clone();
        Box::pin(self.originals.run(async move {
            let reading = own.reading(file).await?;
            Ok(reading.map(|reading| {
                Box::new(Read {
                    runtime,
                    reading: Some(reading),
                }) as Box<dyn Pieces>
            }))
        }))
    }
}

struct Read {
    runtime: Handle,
    reading: Option<Reading>,
}

impl Pieces for Read {
    fn next(&mut self) -> BoxFuture<'_, io::Result<Option<Vec<u8>>>> {
        Box::pin(async move {
            let ended = || io::Error::other("The large-file store stopped.");
            let mut reading = self.reading.take().ok_or_else(ended)?;
            let read = self
                .runtime
                .spawn(async move { (reading.next().await, reading) });
            let (piece, reading) = read.await.map_err(|_| ended())?;
            let piece = piece.map_err(io::Error::other)?;
            self.reading = Some(reading);
            Ok(piece)
        })
    }
}
