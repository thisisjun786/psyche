// SPDX-License-Identifier: AGPL-3.0-only
//! The originals of attached files for a store that keeps its journals elsewhere
//! than in files. They stay in the same folders, so an owner can move from one
//! store to another and back without copying them.
use crate::{
    file::{pool, sync_parent, unsure},
    files::{Leaving, Shelf, Sweep, Vault, base64, hash, hashes, is_hash, named},
    sessions::{decode, owner_id},
};
use base64::Engine;
use psys_outlets::{
    BoxFuture,
    media::Attachment,
    store::{Files, Hold, Library, Pieces, StoreError, Stored},
};
use psys_types::{FileRef, Json, Owner, SessionKey};
use std::{
    collections::{BTreeMap, HashSet},
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};

/// What one owner keeps: in the folder beside the journals, or in the library of
/// the host if it has one.
#[derive(Clone, Debug)]
pub struct Originals {
    root: PathBuf,
    vault: Arc<Vault>,
}

/// The library can only forget an original after a sweep of the folder, so the
/// mark and the lock there keep it in the library as well.
struct Both(Box<dyn Hold>, Box<dyn Hold>);

impl Hold for Both {
    fn commit(self: Box<Self>) {
        self.0.commit();
        self.1.commit();
    }
}

/// Nobody adds an original while this lives. Take it before reading the journals
/// that decide which ones stay.
pub struct Leftovers<'a> {
    root: &'a Path,
    sweep: Sweep<'a>,
    /// What the file journals in this folder name.
    filed: HashSet<String>,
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
    #[must_use]
    pub fn of(root: &Path, owner: &Owner, library: Option<Arc<dyn Library>>) -> Self {
        let journal = root.join(owner_id(owner)).join("journal");
        let shelf = library.map(|library| Shelf::new(library, owner.clone()));
        Self {
            root: root.to_owned(),
            vault: Arc::new(Vault::beside(&journal).sharing(shelf)),
        }
    }

    pub(crate) fn in_vault(vault: Vault) -> Self {
        let root = vault.folder().ancestors().nth(2).unwrap_or(Path::new(""));
        Self {
            root: root.to_owned(),
            vault: Arc::new(vault),
        }
    }

    async fn work<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Vault) -> Result<T, StoreError> + Send + 'static,
    ) -> Result<T, StoreError> {
        let vault = self.vault.clone();
        pool::files(move || work(&vault)).await
    }

    /// A hold for files on their way to the library, and the library.
    async fn begin(&self) -> Result<Option<(Box<dyn Hold>, Arc<dyn Files>)>, StoreError> {
        let Some(library) = self.vault.library() else {
            return Ok(None);
        };
        let hold = self.work(Vault::keep).await?;
        Ok(Some((Box::new(hold), library)))
    }

    /// Whether an interrupted message or withdrawal left something to clear up,
    /// and nobody is at work on it right now.
    #[must_use]
    pub fn unsettled(&self) -> bool {
        let files = self.vault.folder();
        let marked = fs::read_dir(files).is_ok_and(|mut entries| {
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
        let Some(sweep) = self.vault.sweep()? else {
            return Ok(None);
        };
        // One that could not be moved to the other store stays here with its
        // conversation. Read them before the store does, so that one which is moved
        // meanwhile is in either.
        let mut filed = HashSet::new();
        let folder = self.vault.folder().parent().unwrap_or(&self.root);
        for file in fs::read_dir(folder).map_err(unsure)? {
            let path = file.map_err(unsure)?.path();
            if decode(&path).is_none() {
                continue;
            }
            // It can be damaged or from a newer version, so look at the bytes alone.
            match fs::read(&path) {
                Ok(raw) => filed.extend(hashes(&String::from_utf8_lossy(&raw))),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(unsure(e)),
            }
            sweep.spare_tails(&path, &mut filed)?;
        }
        Ok(Some(Leftovers {
            root: &self.root,
            sweep,
            filed,
        }))
    }
}

impl Files for Originals {
    fn put(&self, files: Vec<Attachment>) -> BoxFuture<'_, Result<Stored, StoreError>> {
        Box::pin(async move {
            if let Some((hold, library)) = self.begin().await? {
                let (named, kept) = library.put(files).await?;
                return Ok((named, Box::new(Both(kept, hold)) as Box<dyn Hold>));
            }
            self.work(move |vault| {
                let mut named = Vec::with_capacity(files.len());
                let mut originals = Vec::with_capacity(files.len());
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
                Ok((named, vault.put(&originals)?))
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
            let begun = self.work(|vault| Ok((vault.keep()?, vault.arrive()?)));
            let (hold, mut arriving) = begun.await?;
            while let Some(piece) = bytes.next().await.map_err(unsure)? {
                let written = self.work(move |_| arriving.write(&piece).map(|()| arriving));
                arriving = written.await?;
            }
            let settled = self.work(move |vault| vault.settle(arriving));
            let (sha256, size) = settled.await?;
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
            let here = self.work(move |vault| vault.encoded(&sha256)).await?;
            match self.vault.library() {
                Some(library) if here.is_none() => library.load(file).await,
                _ => Ok(here.map(Arc::from)),
            }
        })
    }

    fn open<'a>(
        &'a self,
        file: &'a FileRef,
    ) -> BoxFuture<'a, Result<Option<Box<dyn Pieces>>, StoreError>> {
        Box::pin(async move {
            let (wanted, shared) = (file.clone(), self.vault.library());
            let stands_in = shared.is_some();
            let here = self.work(move |vault| {
                // Find out now whether the library has to stand in.
                if stands_in && !vault.intact(&wanted.sha256).map_err(unsure)? {
                    return Ok(None);
                }
                vault.leave(&wanted).map_err(unsure)
            });
            if let Some(leaving) = here.await? {
                return Ok(Some(Box::new(Read(Some(leaving))) as Box<dyn Pieces>));
            }
            match shared {
                Some(library) => library.open(file).await,
                None => Ok(None),
            }
        })
    }
}

/// An original beside the journals, read on the threads for files.
struct Read(Option<Leaving>);

impl Pieces for Read {
    fn next(&mut self) -> BoxFuture<'_, io::Result<Option<Vec<u8>>>> {
        Box::pin(async move {
            // An error ends the reading for good.
            let ended = || io::Error::other("This original cannot be read on.");
            let mut leaving = self.0.take().ok_or_else(ended)?;
            let read = pool::files(move || Ok((leaving.next(), leaving))).await;
            let (piece, leaving) = read.map_err(|error| io::Error::other(format!("{error:?}")))?;
            if piece.is_ok() {
                self.0 = Some(leaving);
            }
            piece
        })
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

    /// Delete each original that none of the journals names, here or in a file that
    /// stays in the folder. Give every journal
    /// of the owner, as it was saved.
    ///
    /// # Errors
    /// Fails if a journal cannot be read. Nothing is deleted then.
    pub fn clear<'j>(
        self,
        journals: impl IntoIterator<Item = (&'j SessionKey, &'j [Json])>,
    ) -> Result<(), StoreError> {
        let mut live = self.filed;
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
