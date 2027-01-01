// SPDX-License-Identifier: AGPL-3.0-only
use base64::{Engine as _, engine::general_purpose::STANDARD};
use psys_outlets::{
    BoxFuture,
    media::Attachment,
    store::{Files, Hold, Pieces, StoreError, Stored},
};
use psys_storage::large_files::{
    Bucket, LargeFiles, Reading, Sha256, StoreError as Failure, UsingGuard,
};
use psys_types::FileRef;
use sha2::Digest as _;
use std::{fmt, io, sync::Arc};

/// Screenshots and recordings in the one store for large files. The same bytes
/// are kept once. [`Files::add`] takes a recording too long to hold in memory.
pub struct CaptureFiles(Arc<LargeFiles>);

impl CaptureFiles {
    pub(crate) fn new(files: Arc<LargeFiles>) -> Self {
        Self(files)
    }
}

impl fmt::Debug for CaptureFiles {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CaptureFiles")
    }
}

/// While it lives, no clean-up of the store removes a file.
struct Pinned(#[expect(dead_code, reason = "held for its lock")] UsingGuard);

impl Hold for Pinned {
    fn commit(self: Box<Self>) {}
}

fn unsure(error: impl fmt::Display) -> StoreError {
    StoreError::Unsure(error.to_string())
}

impl Files for CaptureFiles {
    fn put(&self, files: Vec<Attachment>) -> BoxFuture<'_, Result<Stored, StoreError>> {
        Box::pin(async move {
            let files: Vec<_> = files
                .into_iter()
                .map(|file| (Sha256(sha2::Sha256::digest(&file.bytes).into()), file))
                .collect();
            let hold = self.0.using_all(files.iter().map(|(hash, _)| *hash)).await;
            let mut stored = Vec::with_capacity(files.len());
            for (hash, file) in files {
                let size = file.bytes.len() as u64;
                self.0
                    .store_bytes(Bucket::Files, &hash, &file.bytes)
                    .await
                    .map_err(unsure)?;
                stored.push(FileRef {
                    sha256: hash.to_string(),
                    size,
                    mime: file.mime,
                    name: file.name,
                });
            }
            Ok((stored, Box::new(Pinned(hold)) as Box<dyn Hold>))
        })
    }

    fn add<'a>(
        &'a self,
        name: &'a str,
        mime: &'a str,
        bytes: Box<dyn Pieces>,
    ) -> BoxFuture<'a, Result<Stored, StoreError>> {
        Box::pin(async move {
            let bytes = futures_util::stream::try_unfold(bytes, |mut bytes| async {
                Ok::<_, io::Error>(bytes.next().await?.map(|piece| (piece, bytes)))
            });
            let added = self.0.add(Bucket::Files, &mut Box::pin(bytes)).await;
            let (sha256, size) = added.map_err(unsure)?;
            // Until here its late arrival keeps it. A clean-up removes only what is a week old.
            let hold = self.0.using(sha256).await;
            let file = FileRef {
                sha256: sha256.to_string(),
                size,
                mime: mime.into(),
                name: name.into(),
            };
            Ok((vec![file], Box::new(Pinned(hold)) as Box<dyn Hold>))
        })
    }

    fn open<'a>(
        &'a self,
        file: &'a FileRef,
    ) -> BoxFuture<'a, Result<Option<Box<dyn Pieces>>, StoreError>> {
        Box::pin(async move {
            let hash: Sha256 = file.sha256.parse().map_err(unsure)?;
            match self.0.open(Bucket::Files, &hash, file.size).await {
                Ok(reading) => Ok(Some(Box::new(Parts(reading)) as Box<dyn Pieces>)),
                Err(Failure::Missing(_) | Failure::Differs(_)) => Ok(None),
                Err(error) => Err(unsure(error)),
            }
        })
    }

    fn load<'a>(
        &'a self,
        file: &'a FileRef,
    ) -> BoxFuture<'a, Result<Option<Arc<str>>, StoreError>> {
        Box::pin(async move {
            let hash: Sha256 = file.sha256.parse().map_err(unsure)?;
            let mut bytes = Vec::new();
            match self
                .0
                .read_into(Bucket::Files, &hash, file.size, &mut bytes)
                .await
            {
                Ok(()) => Ok(Some(STANDARD.encode(bytes).into())),
                Err(Failure::Missing(_) | Failure::Differs(_)) => Ok(None),
                Err(error) => Err(unsure(error)),
            }
        })
    }
}

struct Parts(Reading);

impl Pieces for Parts {
    fn next(&mut self) -> BoxFuture<'_, io::Result<Option<Vec<u8>>>> {
        Box::pin(async { self.0.next().await.map_err(io::Error::other) })
    }
}
