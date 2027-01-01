// SPDX-License-Identifier: AGPL-3.0-only
//! Hand the journals of a folder over to another store. A file is renamed once
//! the other store has it, and never deleted.
use super::{FileStore, StoreError, sync_parent, unsure};
use crate::{
    family::decode_key,
    files::is_hash,
    sessions::{decode, owner_id},
};
use psys_types::{Json, SessionKey};
use std::{
    fs, io,
    io::BufRead,
    path::{Path, PathBuf},
};

/// A whole journal, locked against every other writer.
pub struct FileJournal {
    pub key: SessionKey,
    pub lines: Vec<Json>,
    pub title: Option<String>,
    /// See [`psys_outlets::store::Writer::doubtful_tail`].
    pub doubtful_tail: Option<u64>,
}

/// The name in the first batch. `None` for a file without a whole line.
fn key_of(path: &Path) -> Result<Option<SessionKey>, StoreError> {
    let mut first = Vec::new();
    let mut reader = io::BufReader::new(fs::File::open(path).map_err(unsure)?);
    reader.read_until(b'\n', &mut first).map_err(unsure)?;
    if !first.ends_with(b"\n") {
        return Ok(None);
    }
    let bad = |_| StoreError::Damaged { seq: 1 };
    let batch: super::Batch = serde_json::from_slice(&first).map_err(bad)?;
    decode_key(&batch.session).map(Some)
}

/// Give every journal in this folder to `take`, which has saved it for good when
/// it returns `true`. Returns the files that stay: a damaged one, one of a newer
/// version, and one that `take` declined. An empty one stays without mention.
///
/// # Errors
/// Fails with `Taken` while another program has one of them open, and with any
/// error of `take`. Repeating the call goes on from there.
pub fn take_file_journals(
    root: &Path,
    mut take: impl FnMut(&FileJournal) -> Result<bool, StoreError>,
) -> Result<Vec<PathBuf>, StoreError> {
    let mut kept = Vec::new();
    let owners = match fs::read_dir(root) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(kept),
        other => other.map_err(unsure)?,
    };
    for owner in owners {
        let owner = owner.map_err(unsure)?;
        if !owner.file_name().to_str().is_some_and(is_hash) || !owner.path().is_dir() {
            continue;
        }
        let mut paths = Vec::new();
        for file in fs::read_dir(owner.path()).map_err(unsure)? {
            paths.push(file.map_err(unsure)?.path());
        }
        paths.retain(|path| decode(path).is_some());
        paths.sort();
        for path in paths {
            match hand_over(&path, &owner.file_name(), &mut take) {
                Ok(true) => {}
                Ok(false) | Err(StoreError::Damaged { .. } | StoreError::Newer { .. }) => {
                    kept.push(path);
                }
                // Another program of this version moved it meanwhile.
                Err(_) if !path.exists() => {}
                Err(error) => return Err(error),
            }
        }
    }
    Ok(kept)
}

fn hand_over(
    path: &Path,
    owner: &std::ffi::OsStr,
    take: &mut impl FnMut(&FileJournal) -> Result<bool, StoreError>,
) -> Result<bool, StoreError> {
    let Some(key) = key_of(path)? else {
        // A file of zero bytes is a session that nobody wrote to. Anything else is
        // the first batch of a crash, and only its own writer may judge it.
        return Ok(fs::metadata(path).map_err(unsure)?.len() == 0);
    };
    if owner.to_str() != Some(&owner_id(&key.owner)) || decode(path).as_ref() != Some(&key.name) {
        return Ok(false);
    }
    let store = FileStore::options(path, false, false).map_err(unsure)?;
    let opened = store.0.lock().map_err(unsure)?.open(key.clone())?;
    let title = path.with_extension("title");
    let journal = FileJournal {
        key,
        doubtful_tail: opened.writer.doubtful_tail(),
        lines: opened.lines,
        title: match fs::read_to_string(&title) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            other => Some(other.map_err(unsure)?),
        },
    };
    if !take(&journal)? {
        return Ok(false);
    }
    fs::rename(path, path.with_extension("jsonl.imported")).map_err(unsure)?;
    if journal.title.is_some() {
        fs::rename(&title, path.with_extension("title.imported")).map_err(unsure)?;
    }
    sync_parent(path).map_err(unsure)?;
    Ok(true)
}
