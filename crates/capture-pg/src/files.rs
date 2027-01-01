// SPDX-License-Identifier: AGPL-3.0-only
use base64::{Engine as _, engine::general_purpose::STANDARD};
use psys_outlets::{
    BoxFuture,
    media::Attachment,
    store::{Files, Hold, StoreError, Stored},
};
use psys_storage::large_files::{Bucket, LargeFiles, Sha256, StoreError as Failure, UsingGuard};
use psys_types::FileRef;
use sha2::Digest as _;
use std::{fmt, sync::Arc};

/// Screenshots and recordings in the one store for large files. The same bytes
/// are kept once. For a recording too long to hold in memory, stream it with
/// [`LargeFiles::store`] into [`Bucket::Files`] and name it by its SHA-256.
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
