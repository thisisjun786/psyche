// SPDX-License-Identifier: AGPL-3.0-only
//! Large inputs of the jobs on one worker computer. A job either streams an input once, or it gets a staged file that
//! the next job with the same input finds in place.
use super::{Bucket, LargeFiles, Reading, Sha256, StoreError};
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::SystemTime;
use tokio::fs::{self, File};
use tokio::io::AsyncWriteExt as _;
use tokio::sync::OnceCell;
use uuid::Uuid;

/// How a job wants an input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Want {
    /// Read from start to end, without a copy on this computer.
    Stream,
    /// A file on this computer, for tools that open a path.
    Stage,
}

pub enum Input {
    Stream(Reading),
    Stage(Staged),
}

#[derive(Debug, thiserror::Error)]
pub enum InputError {
    /// Every other file in the cache is in use, or this one is larger than the cache.
    #[error("the input cache has no room for {0}")]
    Full(Sha256),
    #[error(transparent)]
    Bytes(#[from] StoreError),
}

impl From<io::Error> for InputError {
    fn from(error: io::Error) -> Self {
        Self::Bytes(error.into())
    }
}

struct Entry {
    size: u64,
    /// Grows with every use. The smallest goes first.
    used: u64,
    users: usize,
    /// Set once this process has checked the whole file.
    ready: Arc<OnceCell<()>>,
}

#[derive(Default)]
struct Entries {
    by_hash: HashMap<Sha256, Entry>,
    /// Bytes of all entries, including those still on their way.
    total: u64,
    uses: u64,
}

struct Shared {
    root: PathBuf,
    limit: u64,
    entries: Mutex<Entries>,
}

/// Staged files in a folder of their own, never more than `limit` bytes of them. The least recently used go first, and
/// none goes while a job uses it.
#[derive(Clone)]
pub struct InputCache(Arc<Shared>);

/// A staged file. It stays in place until this is dropped.
pub struct Staged {
    cache: Arc<Shared>,
    sha256: Sha256,
}

impl Shared {
    fn entries(&self) -> MutexGuard<'_, Entries> {
        self.entries.lock().expect("input cache lock poisoned")
    }

    fn path(&self, sha256: &Sha256) -> PathBuf {
        self.root.join(sha256.to_string())
    }

    fn forget(&self, entries: &mut Entries, sha256: &Sha256) -> io::Result<()> {
        match std::fs::remove_file(self.path(sha256)) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        if let Some(entry) = entries.by_hash.remove(sha256) {
            entries.total -= entry.size;
        }
        Ok(())
    }
}

impl Staged {
    #[must_use]
    pub fn path(&self) -> PathBuf {
        self.cache.path(&self.sha256)
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        let mut entries = self.cache.entries();
        let Some(entry) = entries.by_hash.get_mut(&self.sha256) else {
            return;
        };
        entry.users -= 1;
        if entry.users == 0 && !entry.ready.initialized() {
            // Nobody got it, so nothing may count on it. A file that stays is checked again after a restart.
            let _ = self.cache.forget(&mut entries, &self.sha256);
        }
    }
}

impl InputCache {
    /// Use `root` for nothing else. Files that an earlier process staged there are found again.
    ///
    /// # Errors
    /// The folder cannot be made or read.
    pub fn open(root: PathBuf, limit: u64) -> io::Result<Self> {
        std::fs::create_dir_all(&root)?;
        let mut found = Vec::new();
        for entry in std::fs::read_dir(&root)? {
            let entry = entry?;
            let about = entry.metadata()?;
            match entry.file_name().to_string_lossy().parse::<Sha256>() {
                Ok(sha256) => found.push((about.modified()?, sha256, about.len())),
                // What a stopped download left.
                Err(_) if about.is_file() => std::fs::remove_file(entry.path())?,
                Err(_) => {}
            }
        }
        found.sort_by_key(|(modified, ..)| *modified);
        let mut entries = Entries::default();
        for (_, sha256, size) in found {
            entries.uses += 1;
            entries.total += size;
            let entry = Entry {
                size,
                used: entries.uses,
                users: 0,
                ready: Arc::default(),
            };
            entries.by_hash.insert(sha256, entry);
        }
        let cache = Self(Arc::new(Shared {
            root,
            limit,
            entries: Mutex::new(entries),
        }));
        cache.0.room(&mut cache.0.entries(), 0)?;
        Ok(cache)
    }

    /// Hand over an input the way the job asked for. An input without room in the cache is an error and never a stream
    /// in disguise, because the job waits for a path.
    ///
    /// # Errors
    /// [`InputError::Full`], or the store does not have the exact bytes.
    pub async fn take(
        &self,
        store: &LargeFiles,
        bucket: Bucket,
        sha256: &Sha256,
        size: u64,
        want: Want,
    ) -> Result<Input, InputError> {
        Ok(match want {
            Want::Stream => Input::Stream(store.open(bucket, sha256, size).await?),
            Want::Stage => Input::Stage(self.stage(store, bucket, sha256, size).await?),
        })
    }

    /// A checked copy on this computer. Jobs that ask at the same time wait for one download.
    ///
    /// # Errors
    /// As [`Self::take`].
    pub async fn stage(
        &self,
        store: &LargeFiles,
        bucket: Bucket,
        sha256: &Sha256,
        size: u64,
    ) -> Result<Staged, InputError> {
        self.stage_from(sha256, size, || store.open(bucket, sha256, size))
            .await
    }

    /// As [`Self::stage`], for a worker that reaches the store only through what
    /// `open` does, such as [`super::transfer::open`]. It runs only if the file is not here.
    ///
    /// # Errors
    /// As [`Self::take`].
    pub async fn stage_from<F>(
        &self,
        sha256: &Sha256,
        size: u64,
        open: impl FnOnce() -> F,
    ) -> Result<Staged, InputError>
    where
        F: Future<Output = Result<Reading, StoreError>>,
    {
        let (staged, ready) = self.hold(sha256, size)?;
        let path = staged.path();
        ready
            .get_or_try_init(|| async {
                if !intact(&path, sha256, size).await? {
                    fetch(open().await?, &path).await?;
                }
                Ok::<_, InputError>(())
            })
            .await?;
        // The order of use outlives this process. Without it only the order is lost.
        let used = path.clone();
        let _ = tokio::task::spawn_blocking(move || {
            std::fs::File::open(used)?.set_modified(SystemTime::now())
        })
        .await;
        Ok(staged)
    }

    /// Count this job as a user and keep room for the file, before any byte is on its way.
    fn hold(&self, sha256: &Sha256, size: u64) -> Result<(Staged, Arc<OnceCell<()>>), InputError> {
        let shared = &self.0;
        let mut entries = shared.entries();
        entries.uses += 1;
        let used = entries.uses;
        if let Some(entry) = entries.by_hash.get(sha256)
            && entry.size != size
        {
            // A name stands for one content, so one of the two sizes is wrong.
            if entry.users > 0 {
                return Err(StoreError::Differs(*sha256).into());
            }
            shared.forget(&mut entries, sha256)?;
        }
        if !entries.by_hash.contains_key(sha256) {
            if !shared.room(&mut entries, size)? {
                return Err(InputError::Full(*sha256));
            }
            entries.total += size;
            let entry = Entry {
                size,
                used,
                users: 0,
                ready: Arc::default(),
            };
            entries.by_hash.insert(*sha256, entry);
        }
        let entry = entries.by_hash.get_mut(sha256).expect("just there");
        entry.used = used;
        entry.users += 1;
        let ready = Arc::clone(&entry.ready);
        let staged = Staged {
            cache: Arc::clone(shared),
            sha256: *sha256,
        };
        Ok((staged, ready))
    }
}

impl Shared {
    /// Drop what was not used for longest until `size` more bytes fit. Drops nothing if they cannot.
    fn room(&self, entries: &mut Entries, size: u64) -> io::Result<bool> {
        let busy = entries.by_hash.values().filter(|entry| entry.users > 0);
        let busy: u64 = busy.map(|entry| entry.size).sum();
        if busy.saturating_add(size) > self.limit {
            return Ok(false);
        }
        while entries.total.saturating_add(size) > self.limit {
            let idle = entries.by_hash.iter().filter(|(_, entry)| entry.users == 0);
            let oldest = idle.min_by_key(|(_, entry)| entry.used);
            let Some(sha256) = oldest.map(|(sha256, _)| *sha256) else {
                return Ok(false);
            };
            self.forget(entries, &sha256)?;
        }
        Ok(true)
    }
}

/// Whether an earlier process left the exact bytes.
async fn intact(path: &Path, sha256: &Sha256, size: u64) -> io::Result<bool> {
    let file = match File::open(path).await {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    let mut reading = Reading::new(super::chunks(file), *sha256, size);
    loop {
        match reading.next().await {
            Ok(Some(_)) => {}
            Ok(None) => return Ok(true),
            Err(_) => return Ok(false),
        }
    }
}

async fn fetch(mut reading: Reading, path: &Path) -> Result<(), InputError> {
    let partial = super::Partial(path.with_file_name(Uuid::new_v4().to_string()));
    let mut options = File::options();
    options.write(true).create_new(true);
    // A job that wrote to its input would change that of the next one.
    #[cfg(unix)]
    options.mode(0o400);
    let mut file = options.open(&partial.0).await?;
    while let Some(chunk) = reading.next().await? {
        file.write_all(&chunk).await?;
    }
    file.flush().await?;
    fs::rename(&partial.0, path).await?;
    Ok(())
}
