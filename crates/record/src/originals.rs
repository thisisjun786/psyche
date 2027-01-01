// SPDX-License-Identifier: AGPL-3.0-only
//! The originals of attached files for a store that keeps its journals elsewhere
//! than in files. They stay in the same folders, so an owner can move from one
//! store to another and back without copying them.
use crate::{
    file::{sync_parent, unsure},
    files::{Sweep, Vault, base64, hash, is_hash, named},
    sessions::owner_id,
};
use base64::Engine;
use psys_outlets::{
    media::Attachment,
    store::{StoreError, Stored},
};
use psys_types::{FileRef, Json, Owner, SessionKey};
use std::{
    collections::{BTreeMap, HashSet},
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};

/// The folder of one owner. Every call reads or writes files and can wait.
pub struct Originals {
    root: PathBuf,
    folder: PathBuf,
    vault: Vault,
}

/// Nobody adds an original while this lives. Take it before reading the journals
/// that decide which ones stay.
pub struct Leftovers<'a> {
    root: &'a Path,
    sweep: Sweep<'a>,
}

fn create(folder: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.recursive(true).create(folder)?;
    sync_parent(folder)
}

impl Originals {
    /// `root` is the folder given to [`crate::Sessions::with_journals`].
    pub fn of(root: &Path, owner: &Owner) -> Self {
        let folder = root.join(owner_id(owner));
        Self {
            root: root.to_owned(),
            vault: Vault::beside(&folder.join("journal")),
            folder,
        }
    }

    /// Save the originals of one message. None is deleted until the hold goes.
    ///
    /// # Errors
    /// Fails if they cannot be written.
    pub fn put(&self, files: Vec<Attachment>) -> Result<Stored, StoreError> {
        create(&self.folder).map_err(unsure)?;
        let mut refs = Vec::with_capacity(files.len());
        let mut originals = Vec::with_capacity(files.len());
        for file in files {
            let sha256 = hash(&file.bytes);
            refs.push(FileRef {
                sha256: sha256.clone(),
                size: file.bytes.len() as u64,
                mime: file.mime,
                name: file.name,
            });
            originals.push((sha256, file.bytes));
        }
        Ok((refs, self.vault.put(&originals)?))
    }

    /// The original in Base64. `None` if it is gone or damaged.
    ///
    /// # Errors
    /// Fails if it cannot be read.
    pub fn load(&self, file: &FileRef) -> Result<Option<Arc<str>>, StoreError> {
        Ok(self.vault.encoded(&file.sha256)?.map(Arc::from))
    }

    /// Whether an interrupted message or withdrawal left something to clear up,
    /// and nobody is at work on it right now.
    #[must_use]
    pub fn unsettled(&self) -> bool {
        let files = self.folder.join("files");
        let marked = fs::read_dir(&files).is_ok_and(|mut entries| {
            entries.any(|entry| {
                entry.is_ok_and(|e| e.file_name().to_string_lossy().starts_with(".unsettled"))
            })
        });
        marked
            && fs::File::options()
                .read(true)
                .append(true)
                .open(files.join(".lock"))
                .is_ok_and(|lock| lock.try_lock().is_ok() && lock.unlock().is_ok())
    }

    /// `None` if this owner has no originals.
    ///
    /// # Errors
    /// Fails with `Taken` while a message with files is being recorded.
    pub fn leftovers(&self) -> Result<Option<Leftovers<'_>>, StoreError> {
        let sweep = self.vault.sweep()?;
        Ok(sweep.map(|sweep| Leftovers {
            root: &self.root,
            sweep,
        }))
    }
}

impl Leftovers<'_> {
    /// Say on disk that records are about to change, so that
    /// [`Originals::unsettled`] tells after a crash.
    ///
    /// # Errors
    /// Fails if the mark cannot be written. Change no record then.
    pub fn announce(&self) -> Result<(), StoreError> {
        self.sweep.announce()
    }

    /// Delete each original that none of the journals names. Give every journal
    /// of the owner, as it was saved.
    ///
    /// # Errors
    /// Fails if a journal cannot be read. Nothing is deleted then.
    pub fn clear<'j>(
        self,
        journals: impl IntoIterator<Item = (&'j SessionKey, &'j [Json])>,
    ) -> Result<(), StoreError> {
        let mut live = HashSet::new();
        for (key, lines) in journals {
            live.extend(named(lines)?);
            // The end of a file journal that was moved here can name one too.
            let path = crate::file::folder::path(self.root, key);
            if path.parent().is_some_and(Path::is_dir) {
                self.sweep.spare_tails(&path, &mut live)?;
            }
        }
        self.sweep.finish(&live)
    }
}

/// The originals of one owner in a backup, in Base64 by hash.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OriginalsBackup {
    owner: String,
    files: BTreeMap<String, String>,
}

/// Copy the originals of every owner. The journals come from their own store.
///
/// # Errors
/// Fails if the folder cannot be read.
pub fn backup_originals(root: &Path) -> Result<Vec<OriginalsBackup>, StoreError> {
    let mut owners = Vec::new();
    for entry in fs::read_dir(root).map_err(unsure)? {
        let entry = entry.map_err(unsure)?;
        let Some(owner) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let vault = Vault::beside(&entry.path().join("journal"));
        if !is_hash(&owner) || !vault.exists() {
            continue;
        }
        let mut files = BTreeMap::new();
        for file in fs::read_dir(entry.path().join("files")).map_err(unsure)? {
            if let Ok(sha256) = file.map_err(unsure)?.file_name().into_string()
                && is_hash(&sha256)
                && let Some(encoded) = vault.encoded(&sha256)?
            {
                files.insert(sha256, encoded);
            }
        }
        if !files.is_empty() {
            owners.push(OriginalsBackup { owner, files });
        }
    }
    owners.sort_by(|a, b| a.owner.cmp(&b.owner));
    Ok(owners)
}

/// Write them back into an empty folder.
///
/// # Errors
/// Fails if one does not match its hash or cannot be written.
pub fn restore_originals(root: &Path, backup: Vec<OriginalsBackup>) -> Result<(), StoreError> {
    let bad = || unsure("An attached file in the backup does not match its hash.");
    for OriginalsBackup { owner, files } in backup {
        if !is_hash(&owner) {
            return Err(bad());
        }
        let mut originals = Vec::with_capacity(files.len());
        for (sha256, encoded) in files {
            let bytes = base64().decode(encoded).map_err(|_| bad())?;
            if !is_hash(&sha256) || hash(&bytes) != sha256 {
                return Err(bad());
            }
            originals.push((sha256, bytes.into()));
        }
        let folder = root.join(owner);
        create(&folder).map_err(unsure)?;
        Vault::beside(&folder.join("journal"))
            .put(&originals)?
            .commit();
    }
    Ok(())
}
