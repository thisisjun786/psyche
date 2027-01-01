// SPDX-License-Identifier: AGPL-3.0-only
//! Journals as files, one folder for each owner. This needs no database.
use super::{
    DirectoryLock, FileStore, Journal, private, purge, read_only, snapshot, sync_parent, unsure,
};
use crate::{
    Journals, SessionStore, Sessions,
    files::unique,
    journals::{Copying, Editing, Edition},
    sessions::{Temporary, decode, owner_id},
};
use psys_outlets::{
    BoxFuture, Store,
    store::{Library, StoreError},
};
use psys_types::{Json, Owner, SessionKey};
use std::{
    collections::HashMap,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError, Weak},
    time::{Duration, Instant, SystemTime},
};

/// A second write within one tick of the file clock can leave the time and length as they
/// were. Files changed this recently are read again. FAT has the coarsest clock, two seconds.
const TICK: Duration = Duration::from_secs(2);

/// How long an edit waits for a fork or a purge of the same owner.
const PATIENCE: Duration = Duration::from_secs(3);

pub(crate) struct Folder {
    root: PathBuf,
    /// The journals that this process has open, so that an edit reaches one
    /// without its writer giving up the lock. One file can have more than one:
    /// an attempt to open a running conversation again is here until it fails.
    live: Mutex<HashMap<PathBuf, Vec<Weak<Mutex<Journal>>>>>,
}

pub(crate) fn path(root: &Path, key: &SessionKey) -> PathBuf {
    use std::fmt::Write;
    let mut name = String::from("s");
    for byte in key.name.bytes() {
        write!(name, "{byte:02x}").expect("writing to a string");
    }
    root.join(owner_id(&key.owner))
        .join(name)
        .with_extension("jsonl")
}

/// `None` if a further write could go unnoticed.
fn edition(path: &Path) -> Option<Edition> {
    let file = fs::metadata(path).ok()?;
    let modified = file.modified().ok()?;
    if modified.elapsed().ok()? < TICK {
        return None;
    }
    let modified = modified.duration_since(SystemTime::UNIX_EPOCH).ok()?;
    let stamp = format!("{}/{}", file.len(), modified.as_nanos());
    // Unlike the modification time, no caller can set the change time back.
    #[cfg(unix)]
    let stamp = {
        use std::os::unix::fs::MetadataExt;
        let changed = (file.dev(), file.ino(), file.ctime(), file.ctime_nsec());
        format!("{stamp}/{changed:?}")
    };
    Some(stamp)
}

impl Folder {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            live: Mutex::default(),
        }
    }

    fn path(&self, key: &SessionKey) -> PathBuf {
        path(&self.root, key)
    }

    /// The open journal of a file: the one that holds the lock, or else the newest.
    fn live(&self, path: &Path) -> Result<Option<Arc<Mutex<Journal>>>, StoreError> {
        let mut open: Vec<_> = {
            let live = self.live.lock().unwrap_or_else(PoisonError::into_inner);
            let journals = live.get(path).into_iter().flatten();
            journals.filter_map(Weak::upgrade).collect()
        };
        for journal in &open {
            if journal.lock().map_err(unsure)?.locked {
                return Ok(Some(journal.clone()));
            }
        }
        Ok(open.pop())
    }

    // A snapshot holds the root exclusively until the host has also taken
    // its database snapshot. Ordinary writers still run concurrently.
    fn writing(&self) -> io::Result<Option<DirectoryLock>> {
        #[cfg(unix)]
        {
            let root = fs::File::open(&self.root)?;
            root.try_lock_shared()?;
            Ok(Some(DirectoryLock(root)))
        }
        #[cfg(not(unix))]
        Ok(None)
    }

    fn keep(&self, key: &SessionKey, store: FileStore) -> SessionStore {
        let mut live = self.live.lock().unwrap_or_else(PoisonError::into_inner);
        live.retain(|_, journals| {
            journals.retain(|journal| journal.strong_count() > 0);
            !journals.is_empty()
        });
        let journals = live.entry(self.path(key)).or_default();
        journals.push(Arc::downgrade(&store.0));
        SessionStore::new(store)
    }
}

impl Journals for Folder {
    fn list(&self, owner: &Owner) -> Result<Vec<(String, Option<Edition>)>, StoreError> {
        let dir = match fs::read_dir(self.root.join(owner_id(owner))) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
            other => other.map_err(unsure)?,
        };
        let mut found = Vec::new();
        for file in dir {
            let path = file.map_err(unsure)?.path();
            if let Some(name) = decode(&path) {
                found.push((name, edition(&path)));
            }
        }
        found.sort();
        Ok(found)
    }

    fn lines(&self, key: &SessionKey) -> Result<Vec<Json>, StoreError> {
        snapshot(&self.path(key), key)
    }

    fn first(&self, key: &SessionKey) -> Result<Option<Json>, StoreError> {
        super::first_line(&self.path(key), key)
    }

    fn title(&self, key: &SessionKey) -> Result<Option<String>, StoreError> {
        match fs::read_to_string(self.path(key).with_extension("title")) {
            Ok(title) => Ok(Some(title)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(unsure(e)),
        }
    }

    fn set_title(&self, key: &SessionKey, title: &str) -> io::Result<()> {
        let _guard = self.writing()?;
        let path = self.path(key);
        fs::metadata(&path)?;
        let temp = Temporary(path.with_file_name(unique(".writing")));
        let mut file = private().create_new(true).write(true).open(&temp.0)?;
        file.write_all(title.as_bytes())?;
        file.sync_all()?;
        fs::rename(&temp.0, path.with_extension("title"))?;
        sync_parent(&path)
    }

    fn create(
        &self,
        key: &SessionKey,
        library: Option<&Arc<dyn Library>>,
    ) -> io::Result<SessionStore> {
        let path = self.path(key);
        let dir = self.root.join(owner_id(&key.owner));
        let mut folders = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            folders.mode(0o700);
        }
        folders.recursive(true).create(&self.root)?;
        let guard = self.writing()?;
        folders.create(&dir)?;
        sync_parent(&dir)?;
        let store = FileStore::options(&path, true, true)?;
        Ok(self.keep(key, store.in_directory(library, key, guard)))
    }

    fn resume(
        &self,
        key: &SessionKey,
        library: Option<&Arc<dyn Library>>,
    ) -> io::Result<SessionStore> {
        let guard = self.writing()?;
        let store = FileStore::options(&self.path(key), false, false)?;
        Ok(self.keep(key, store.in_directory(library, key, guard)))
    }

    fn held(&self, key: &SessionKey) -> io::Result<bool> {
        let file = fs::File::open(self.path(key))?;
        match file.try_lock_shared() {
            Ok(()) => file.unlock().map(|()| false),
            Err(fs::TryLockError::WouldBlock) => Ok(true),
            Err(fs::TryLockError::Error(error)) => Err(error),
        }
    }

    /// Publish only after the complete copy is synced.
    fn fork<'a>(
        &'a self,
        from: &'a SessionKey,
        to: &'a SessionKey,
        copy: Copying,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(async move {
            let _guard = self.writing().map_err(unsure)?;
            // Prevent publication of a pre-erasure snapshot after the sweep.
            let _publication = Sessions::at(&self.root).publication_lock(from)?;
            let lines = copy(snapshot(&self.path(from), from)?)?;
            let path = self.path(to);
            let temp = Temporary::path(&path);
            let store = FileStore::options(&temp, true, true).map_err(unsure)?;
            let guard = Temporary(temp);
            let mut writer = store.open(to.clone()).await?.writer;
            store.append(&mut writer, 0, &lines).await?;
            fs::hard_link(&guard.0, &path).map_err(|e| {
                if e.kind() == io::ErrorKind::AlreadyExists {
                    StoreError::Taken
                } else {
                    unsure(e)
                }
            })?;
            sync_parent(&path).map_err(unsure)
        })
    }

    fn edit(&self, key: &SessionKey, change: Editing) -> Result<usize, StoreError> {
        let _guard = self.writing().map_err(unsure)?;
        // A fork that read the old words is published before this goes on.
        let sessions = Sessions::at(&self.root);
        let until = Instant::now() + PATIENCE;
        let _publication = loop {
            match sessions.publication_lock(key) {
                Err(StoreError::Taken) if Instant::now() < until => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                other => break other?,
            }
        };
        let path = self.path(key);
        let handle = match self.live(&path)? {
            Some(handle) => handle,
            None => FileStore::options(&path, false, false).map_err(unsure)?.0,
        };
        let mut journal = handle.lock().map_err(unsure)?;
        if !journal.locked {
            purge::lock(&journal.file)?;
            journal.locked = true;
        }
        let mut batches = Vec::new();
        let (mut lines, torn) = read_only(&path, key, Some(&mut batches))?;
        if torn {
            return Err(unsure("A torn journal needs recovery before an edit."));
        }
        let changes = change(&lines)?;
        if changes.is_empty() {
            return Ok(0);
        }
        let count = changes.len();
        for (seq, line) in changes {
            let index = usize::try_from(seq).ok().and_then(|seq| seq.checked_sub(1));
            let old = index.and_then(|index| lines.get_mut(index));
            *old.ok_or(StoreError::Damaged { seq })? = line;
        }
        journal.replace(&crate::erase::Snapshot::new(key.clone(), lines, batches)?)?;
        journal.edited = true;
        Ok(count)
    }
}
