// SPDX-License-Identifier: AGPL-3.0-only
//! A replacement is locked before publication. The old lock survives until
//! the rename, parent sync and identity check of its successor have finished.
use super::*;
use crate::{
    Sessions,
    erase::{Codes, Copies, Snapshot, scope},
    files::{Vault, named},
    sessions::Temporary,
};
use psys_outlets::store::{Library, Purge};
use psys_types::{At, SourceRef};
use std::{collections::HashSet, fs, sync::Weak, thread};

#[derive(Debug)]
pub(super) struct Eraser(pub(super) Weak<Mutex<Journal>>);

impl Purge for Eraser {
    fn purge<'a>(
        &'a self,
        writer: &'a Writer,
        after: u64,
        fallen: &'a [SourceRef],
        at: At,
    ) -> BoxFuture<'a, Result<Vec<Json>, StoreError>> {
        Box::pin(async move {
            let handle = self.0.upgrade().ok_or(StoreError::Taken)?;
            let key = writer.key().clone();
            let fence = writer.fence();
            let fallen = fallen.iter().map(|s| s.id.clone()).collect();
            pool::run(handle, move |journal| {
                if journal.fence != Some(fence)
                    || journal.key.as_ref() != Some(&key)
                    || journal.after != after
                {
                    return Err(StoreError::Taken);
                }
                journal.check_path()?;
                journal.fence = None;
                let lines = journal.purge(&key, fallen, at)?;
                journal.check_path()?;
                journal.fence = Some(fence);
                journal.after = lines.len() as u64;
                journal.edited = false;
                Ok(lines)
            })
            .await
        })
    }

    fn edited<'a>(
        &'a self,
        writer: &'a Writer,
    ) -> BoxFuture<'a, Result<Option<Vec<Json>>, StoreError>> {
        Box::pin(async move {
            let handle = self.0.upgrade().ok_or(StoreError::Taken)?;
            // Nearly every time nothing changed, and that needs no other thread.
            if handle.try_lock().is_ok_and(|journal| !journal.edited) {
                return Ok(None);
            }
            let (key, fence) = (writer.key().clone(), writer.fence());
            pool::run(handle, move |journal| {
                if !journal.edited {
                    return Ok(None);
                }
                if journal.fence != Some(fence) || journal.key.as_ref() != Some(&key) {
                    return Err(StoreError::Taken);
                }
                journal.check_path()?;
                let (lines, _) = read_only(&journal.path, &key, None)?;
                journal.edited = false;
                Ok(Some(lines))
            })
            .await
        })
    }
}

impl FileStore {
    pub(crate) fn in_directory(
        mut self,
        library: Option<&Arc<dyn Library>>,
        key: &SessionKey,
        guard: Option<DirectoryLock>,
    ) -> Self {
        // Bind only Sessions-created handles to their absolute owner root.
        let journal = Arc::get_mut(&mut self.0)
            .expect("unpublished journal")
            .get_mut()
            .expect("new journal");
        journal.root_guard = guard;
        journal.key = Some(key.clone());
        let root = journal.path.ancestors().nth(2).expect("session root");
        journal.directory = Some(Sessions::at(root).with_library(library.cloned()));
        self
    }
}

pub(super) fn lock(file: &File) -> Result<(), StoreError> {
    file.try_lock().map_err(|error| match error {
        fs::TryLockError::WouldBlock => StoreError::Taken,
        fs::TryLockError::Error(e) => unsure(e),
    })
}

impl Sessions {
    pub(crate) fn publication_lock(&self, key: &SessionKey) -> Result<DirectoryLock, StoreError> {
        let path = self.path(key);
        let dir = path.parent().ok_or(StoreError::Taken)?;
        #[cfg(unix)]
        let file = File::open(dir).map_err(unsure)?;
        #[cfg(not(unix))]
        let file = File::options()
            .read(true)
            .append(true)
            .create(true)
            .open(dir.join(".publication"))
            .map_err(unsure)?;
        lock(&file)?;
        Ok(DirectoryLock(file))
    }
}

fn check_regular(path: &Path) -> Result<(), StoreError> {
    let meta = fs::symlink_metadata(path).map_err(unsure)?;
    if !meta.is_file() {
        return Err(unsure(REPLACED));
    }
    #[cfg(unix)]
    if meta.nlink() != 1 {
        return Err(unsure("Cannot erase a journal with other links."));
    }
    Ok(())
}

fn read(path: &Path, key: &SessionKey) -> Result<Snapshot, StoreError> {
    check_regular(path)?;
    let mut batches = Vec::new();
    let (lines, torn) = read_only(path, key, Some(&mut batches))?;
    if torn {
        return Err(unsure("A torn journal needs recovery before erasure."));
    }
    Snapshot::new(key.clone(), lines, batches)
}

/// Work on many journals at once, since a person waits for all of them. The
/// results come in any order. Without more threads the caller does it all.
fn together<T: Send, R: Send>(
    journals: Vec<T>,
    work: impl Fn(T) -> Result<R, StoreError> + Sync,
) -> Result<Vec<R>, StoreError> {
    let threads = thread::available_parallelism().map_or(1, usize::from);
    let threads = threads.min(journals.len());
    let queue = Mutex::new(journals.into_iter());
    let next = || queue.lock().expect("no panic while it is held").next();
    let worker = || {
        std::iter::from_fn(next)
            .map(&work)
            .collect::<Result<Vec<_>, _>>()
    };
    thread::scope(|scope| {
        let spawn = |_| thread::Builder::new().spawn_scoped(scope, worker).ok();
        let helpers: Vec<_> = (1..threads).filter_map(spawn).collect();
        let own = worker();
        let others = helpers.into_iter().map(|helper| {
            let done = helper.join();
            done.unwrap_or_else(|_| Err(unsure("A journal reader panicked.")))
        });
        let parts: Vec<_> = std::iter::once(own).chain(others).collect();
        let parts: Result<Vec<_>, _> = parts.into_iter().collect();
        Ok(parts?.into_iter().flatten().collect())
    })
}

impl Journal {
    fn purge(
        &mut self,
        key: &SessionKey,
        fallen: HashSet<String>,
        at: At,
    ) -> Result<Vec<Json>, StoreError> {
        // No message can bring a new original from here on, so the journals
        // read below name all that stay.
        let vault = match &self.directory {
            Some(db) => db.vault(&self.path, &key.owner),
            None => Vault::beside(&self.path),
        };
        let sweep = match &self.directory {
            Some(_) => vault.sweep()?,
            None => None,
        };
        let mut live = HashSet::new();
        let mut main = read(&self.path, key)?;
        if main.lines.len() as u64 != self.after {
            return Err(StoreError::Taken);
        }
        let mut copies = Copies::default();
        let mut codes = Codes::new();
        main.collect(&fallen, &mut copies, &mut codes)?;
        let mut siblings = Vec::new();
        let _publication = self
            .directory
            .as_ref()
            .map(|db| db.publication_lock(key))
            .transpose()?;
        if let Some(db) = &self.directory {
            let mut others = db.keys(&key.owner)?;
            others.retain(|other| other != key);
            siblings = together(others, |other| {
                let path = db.path(&other);
                read(&path, &other).map(|snapshot| (path, snapshot))
            })?;
        }
        for (_, snapshot) in &mut siblings {
            snapshot.collect(&fallen, &mut copies, &mut codes)?;
        }
        let journals: Vec<&Snapshot> = std::iter::once(&main)
            .chain(siblings.iter().map(|(_, snapshot)| snapshot))
            .collect();
        let mut scopes = scope(&journals, &copies, &codes);
        let siblings = siblings.into_iter().zip(scopes.split_off(1)).collect();
        let copies = &scopes[0];
        Self::check_tails(&self.path, copies)?;
        let siblings = together(siblings, |((path, mut snapshot), copies)| {
            let before = snapshot.lines.clone();
            let rewritten = snapshot.rewrite(&copies, false, at)?;
            let files = named(&snapshot.lines)?;
            Ok((path, snapshot, copies, before, rewritten, files))
        })?;
        // Do not take over a live sibling or run normal tail repair on its
        // behalf. Recheck the exact snapshot after acquiring its writer lock.
        let mut pending = Vec::new();
        for (path, snapshot, copies, before, rewritten, files) in siblings {
            if let Some(sweep) = &sweep {
                live.extend(files);
                sweep.spare_tails(&path, &mut live)?;
            }
            if !rewritten {
                Self::check_tails(&path, &copies)?;
                continue;
            }
            let store = FileStore::options(&path, false, false).map_err(unsure)?;
            {
                let mut sibling = store.0.lock().map_err(unsure)?;
                lock(&sibling.file)?;
                sibling.locked = true;
                sibling.check_path()?;
                Self::check_tails(&path, &copies)?;
                if read(&path, &snapshot.key)?.lines != before {
                    return Err(StoreError::Taken);
                }
            }
            pending.push((store, snapshot));
        }
        let changed = main.rewrite(copies, true, at)?;
        if let Some(sweep) = &sweep {
            live.extend(named(&main.lines)?);
            sweep.spare_tails(&self.path, &mut live)?;
            sweep.announce()?;
        }
        for (store, snapshot) in pending {
            store.0.lock().map_err(unsure)?.replace(&snapshot)?;
        }
        if changed {
            self.replace(&main)?;
        }
        // Every record is clean and synced. Only now may an original go.
        if let Some(sweep) = sweep {
            sweep.finish(&live)?;
        }
        Ok(main.lines)
    }

    // A saved tail can be the only evidence of a completed action. Never
    // overwrite that evidence or report success over a recoverable copy.
    fn check_tails(path: &Path, copies: &Copies) -> Result<(), StoreError> {
        for (_, path) in tails(path).map_err(unsure)? {
            check_regular(&path)?;
            let raw = fs::read(path).map_err(unsure)?;
            if copies.copied_json(&String::from_utf8_lossy(&raw)) {
                return Err(unsure(
                    "Saved journal evidence needs reconciliation before erasure.",
                ));
            }
        }
        Ok(())
    }

    pub(super) fn replace(&mut self, snapshot: &Snapshot) -> Result<(), StoreError> {
        self.check_path()?;
        check_regular(&self.path)?;
        let temp = Temporary::path(&self.path);
        let mut options = private();
        options.create_new(true).read(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(self.file.metadata().map_err(unsure)?.mode() & 0o600);
        }
        let mut file = options.open(&temp).map_err(unsure)?;
        let guard = Temporary(temp);
        lock(&file)?;
        snapshot.write_batches(&mut file)?;
        file.sync_all().map_err(unsure)?;
        #[cfg(unix)]
        let meta = file.metadata().map_err(unsure)?;
        check_regular(&guard.0)?;
        #[cfg(unix)]
        {
            let staged = fs::metadata(&guard.0).map_err(unsure)?;
            if (staged.dev(), staged.ino()) != (meta.dev(), meta.ino()) {
                return Err(unsure(REPLACED));
            }
        }
        self.check_path()?;
        check_regular(&self.path)?;
        fs::rename(&guard.0, &self.path).map_err(unsure)?;
        let _old = std::mem::replace(&mut self.file, file);
        #[cfg(unix)]
        {
            self.file_id = (meta.dev(), meta.ino());
        }
        sync_parent(&self.path).map_err(unsure)?;
        self.check_path()
    }
}

impl Snapshot {
    pub(super) fn write_batches(&self, file: &mut File) -> Result<(), StoreError> {
        let mut start = 0;
        for &len in &self.batches {
            let bytes = encode_batch(&self.key, start as u64, &self.lines[start..start + len])?;
            file.write_all(&bytes).map_err(unsure)?;
            start += len;
        }
        if start != self.lines.len() {
            return Err(StoreError::Taken);
        }
        Ok(())
    }
}
