// SPDX-License-Identifier: AGPL-3.0-only
use crate::{Error, catalog::lookup};
use sha2::{Digest, Sha256};
use std::io::{self, Read, Write};
use std::path::Path;
use std::time::Duration;

// All pinned files are below 161 MB. Bound reads even for a damaged cache.
fn verified(reader: impl Read, hash: &str) -> Result<Vec<u8>, Error> {
    let mut bytes = Vec::new();
    reader.take(162_000_000).read_to_end(&mut bytes)?;
    if format!("{:x}", Sha256::digest(&bytes)) != hash {
        return Err(Error::Digest(hash.to_owned()));
    }
    Ok(bytes)
}

pub(crate) fn load(cache: &Path, hash: &str) -> Result<Vec<u8>, Error> {
    verified(std::fs::File::open(cache.join(hash))?, hash)
}

/// Download missing or damaged files into a caller-owned directory.
/// Returns an error for unknown models, failed downloads or invalid bytes.
pub fn fetch(cache: &Path, model: &str) -> Result<(), Error> {
    let m = lookup(model)?;
    std::fs::create_dir_all(cache)?;
    for (file, hash) in [
        ("tokenizer.json", m.tokenizer),
        ("onnx/model.onnx", m.weights),
    ] {
        match load(cache, hash) {
            Ok(_) => continue,
            Err(Error::Io(e)) if e.kind() == io::ErrorKind::NotFound => {}
            Err(Error::Digest(_)) => {}
            Err(e) => return Err(e),
        }
        let url = format!(
            "https://huggingface.co/{}/resolve/{}/{file}",
            m.id, m.revision
        );
        let mut response = ureq::get(url)
            .config()
            .timeout_global(Some(Duration::from_secs(180)))
            .https_only(true)
            .build()
            .call()?;
        let bytes = verified(response.body_mut().as_reader(), hash)?;
        let mut tmp = tempfile::NamedTempFile::new_in(cache)?;
        tmp.write_all(&bytes)?;
        tmp.persist(cache.join(hash)).map_err(|e| e.error)?;
    }
    Ok(())
}

#[test]
fn corrupted_tokenizer_is_rejected_before_parsing() {
    let cache = tempfile::tempdir().unwrap();
    let model = lookup(crate::DEFAULT_EMBED).unwrap();
    std::fs::write(cache.path().join(model.tokenizer), b"{}").unwrap();
    assert!(matches!(
        crate::LocalEmbed::open(cache.path(), model.id),
        Err(Error::Digest(_))
    ));
}
