// SPDX-License-Identifier: AGPL-3.0-only
//! The pictures and other files that a question for a space names. They stay where the person
//! put them, beside the questions. A record holds only the name and the digest of what was shown.
use base64::{Engine as _, engine::general_purpose::STANDARD};
use psys_outlets::{
    BoxFuture,
    store::{Files, Pieces, StoreError, Stored},
};
use psys_types::{Attachment, FileRef};
use sha2::{Digest, Sha256};
use std::{
    io,
    path::{Component, Path, PathBuf},
    sync::Arc,
};

/// The folder of the questions.
#[derive(Debug, Default)]
pub(crate) struct Pictures(PathBuf);

fn mime(name: &str) -> &'static str {
    let kind = Path::new(name).extension().unwrap_or_default();
    match kind.to_string_lossy().to_lowercase().as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "pdf" => "application/pdf",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "mp4" => "video/mp4",
        _ => "application/octet-stream",
    }
}

impl Pictures {
    pub fn new(home: &Path) -> Self {
        Self(home.join("spaces"))
    }

    fn bytes(&self, name: &str) -> io::Result<Vec<u8>> {
        let path = Path::new(name);
        let plain = |part| matches!(part, Component::Normal(_));
        if !path.components().all(plain) {
            return Err(io::Error::other("name a file beside the questions"));
        }
        std::fs::read(self.0.join(path))
    }

    /// The file as it is now.
    pub fn named(&self, name: &str) -> io::Result<FileRef> {
        let bytes = self.bytes(name)?;
        Ok(FileRef {
            sha256: base16ct::lower::encode_string(&Sha256::digest(&bytes)),
            size: bytes.len() as u64,
            mime: mime(name).into(),
            name: name.into(),
        })
    }
}

fn read_only() -> StoreError {
    StoreError::Unsure("the files of a space are only read".into())
}

impl Files for Pictures {
    fn put(&self, _: Vec<Attachment>) -> BoxFuture<'_, Result<Stored, StoreError>> {
        Box::pin(async { Err(read_only()) })
    }

    fn add<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        _: Box<dyn Pieces>,
    ) -> BoxFuture<'a, Result<Stored, StoreError>> {
        Box::pin(async { Err(read_only()) })
    }

    /// `None` also if somebody put another file in its place.
    fn load<'a>(
        &'a self,
        file: &'a FileRef,
    ) -> BoxFuture<'a, Result<Option<Arc<str>>, StoreError>> {
        Box::pin(async move {
            let Ok(bytes) = self.bytes(&file.name) else {
                return Ok(None);
            };
            let same = base16ct::lower::encode_string(&Sha256::digest(&bytes)) == file.sha256;
            Ok(same.then(|| STANDARD.encode(bytes).into()))
        })
    }

    fn open<'a>(
        &'a self,
        _: &'a FileRef,
    ) -> BoxFuture<'a, Result<Option<Box<dyn Pieces>>, StoreError>> {
        Box::pin(async { Ok(None) })
    }
}
