// SPDX-License-Identifier: AGPL-3.0-only
use super::{Bytes, Sha256, StoreError};
use futures_util::{Stream, StreamExt as _, stream};
use sha2::Digest as _;

/// One object on its way out, checked as it is read.
pub struct Reading {
    bytes: Bytes,
    sha256: Sha256,
    size: u64,
    read: u64,
    hasher: Option<sha2::Sha256>,
}

impl Reading {
    pub(super) fn new(bytes: Bytes, sha256: Sha256, size: u64) -> Self {
        Self {
            bytes,
            sha256,
            size,
            read: 0,
            hasher: Some(sha2::Sha256::new()),
        }
    }

    #[must_use]
    pub fn size(&self) -> u64 {
        self.size
    }

    /// The next piece, or `None` after the last one. The last piece waits for the check of the whole object.
    ///
    /// # Errors
    /// [`StoreError::Differs`] for bytes that are not the named ones, also when they end early.
    pub async fn next(&mut self) -> Result<Option<Vec<u8>>, StoreError> {
        let differs = StoreError::Differs(self.sha256);
        let chunk = self.bytes.next().await.transpose()?;
        let Some(hasher) = &mut self.hasher else {
            return match chunk {
                None => Ok(None),
                Some(_) => Err(differs),
            };
        };
        if let Some(chunk) = &chunk {
            self.read += chunk.len() as u64;
            hasher.update(chunk);
        }
        if self.read > self.size || (chunk.is_none() && self.read < self.size) {
            return Err(differs);
        }
        if self.read == self.size {
            let found = self.hasher.take().map(|hasher| hasher.finalize());
            if found.is_none_or(|found| found[..] != self.sha256.0) {
                return Err(differs);
            }
        }
        Ok(chunk)
    }

    /// The same pieces as a stream, which ends at the first error.
    pub fn into_stream(self) -> impl Stream<Item = Result<Vec<u8>, StoreError>> + Send {
        stream::try_unfold(self, |mut reading| async {
            Ok(reading.next().await?.map(|chunk| (chunk, reading)))
        })
    }
}
