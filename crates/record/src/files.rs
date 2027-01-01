// SPDX-License-Identifier: AGPL-3.0-only
//! Originals of attached files and of those a tool returned, one folder for each owner. A journal names
//! them by hash. The records of an owner decide which ones stay, so a crash
//! can leave an original too many but never a record without its original.
use crate::{
    Sessions, codec,
    file::{DirectoryLock, settled, sync_parent, tails, unsure},
    sessions::Temporary,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use psys_outlets::store::{Hold, StoreError};
use psys_types::{Entry, FileRef, Json, Message, Owner};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const FOLDER: &str = "files";
const LOCK: &str = ".lock";
/// Left while originals and records may disagree. It ends with the work.
const MARK: &str = ".unsettled";
/// Saving the originals of one message takes less.
const PATIENCE: Duration = Duration::from_secs(10);

pub(crate) fn is_hash(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub(crate) fn hash(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let digest = Sha256::digest(bytes);
    digest.iter().fold(String::new(), |mut hex, byte| {
        write!(hex, "{byte:02x}").expect("writing to a string");
        hex
    })
}

/// The originals that these journal lines name.
pub(crate) fn named(lines: &[Json]) -> Result<HashSet<String>, StoreError> {
    let mut found = HashSet::new();
    for (index, line) in lines.iter().enumerate() {
        if !line.0.contains("\"files\"") {
            continue;
        }
        let bad = || StoreError::Damaged {
            seq: index as u64 + 1,
        };
        let data: serde_json::Value = serde_json::from_str(&line.0).map_err(|_| bad())?;
        if let Some(raw) = data.get("item")
            && let Entry::Words(Message { files, .. })
            | Entry::ToolResult { files, .. }
            | Entry::LateTool { files, .. } = codec::decode(raw)?.event
        {
            found.extend(files.into_iter().map(|file| file.sha256));
        }
    }
    Ok(found)
}

pub(crate) struct Vault(PathBuf);

/// Nobody else adds or deletes an original while this lives.
pub(crate) struct Sweep<'a> {
    vault: &'a Vault,
    _lock: DirectoryLock,
}

struct Kept {
    mark: PathBuf,
    _lock: DirectoryLock,
}

impl Hold for Kept {
    fn commit(self: Box<Self>) {
        // One that stays only costs the next opening a look.
        let _ = fs::remove_file(&self.mark);
    }
}

fn options() -> fs::OpenOptions {
    let mut options = File::options();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

/// A process number can come back after a crash, so the time is part of it.
fn unique(prefix: &str) -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    format!(
        "{prefix}-{}-{}-{}",
        std::process::id(),
        now.as_nanos(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

fn read(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match path.symlink_metadata() {
        Ok(found) if found.is_file() => fs::read(path).map(Some),
        Ok(_) => Ok(None),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

impl Vault {
    /// The folder of an owner's journals holds the one for their originals.
    pub fn beside(journal: &Path) -> Self {
        Self(journal.with_file_name(FOLDER))
    }

    pub fn exists(&self) -> bool {
        self.0.is_dir()
    }

    fn lock(&self, exclusive: bool, patience: Duration) -> Result<DirectoryLock, StoreError> {
        let mut options = File::options();
        options.read(true).append(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(self.0.join(LOCK)).map_err(unsure)?;
        let until = Instant::now() + patience;
        loop {
            let locked = if exclusive {
                file.try_lock()
            } else {
                file.try_lock_shared()
            };
            match locked {
                Ok(()) => return Ok(DirectoryLock(file)),
                Err(fs::TryLockError::WouldBlock) if Instant::now() < until => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(fs::TryLockError::WouldBlock) => return Err(StoreError::Taken),
                Err(fs::TryLockError::Error(e)) => return Err(unsure(e)),
            }
        }
    }

    fn mark(&self) -> Result<PathBuf, StoreError> {
        let path = self.0.join(unique(MARK));
        options()
            .open(&path)
            .and_then(|file| file.sync_all())
            .and_then(|()| sync_parent(&path))
            .map_err(unsure)?;
        Ok(path)
    }

    fn marked(&self) -> io::Result<bool> {
        if !self.exists() {
            return Ok(false);
        }
        for entry in fs::read_dir(&self.0)? {
            let name = entry?.file_name();
            if name.as_encoded_bytes().starts_with(MARK.as_bytes()) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn create(&self) -> Result<(), StoreError> {
        let mut folder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            folder.mode(0o700);
        }
        match folder.create(&self.0) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => Err(unsure(e)),
            _ => sync_parent(&self.0).map_err(unsure),
        }
    }

    fn write(&self, sha256: &str, bytes: &[u8]) -> io::Result<()> {
        let path = self.0.join(sha256);
        // The same file again. Replace one that no longer matches its name.
        if read(&path)?.is_some_and(|old| old == bytes) {
            return Ok(());
        }
        let temp = Temporary(self.0.join(unique(".writing")));
        let mut file = options().open(&temp.0)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&temp.0, &path)?;
        sync_parent(&path)
    }

    /// Save originals, and keep every sweep away until the hold goes.
    pub fn put(&self, files: &[(String, Arc<[u8]>)]) -> Result<Box<dyn Hold>, StoreError> {
        self.create()?;
        let lock = self.lock(false, PATIENCE)?;
        let kept = Kept {
            mark: self.mark()?,
            _lock: lock,
        };
        for (sha256, bytes) in files {
            self.write(sha256, bytes).map_err(unsure)?;
        }
        Ok(Box::new(kept))
    }

    /// The original, or `None` if it is gone or no longer matches its hash.
    pub fn load(&self, sha256: &str) -> Result<Option<Vec<u8>>, StoreError> {
        if !is_hash(sha256) {
            return Ok(None);
        }
        let bytes = read(&self.0.join(sha256)).map_err(unsure)?;
        Ok(bytes.filter(|bytes| hash(bytes) == sha256))
    }

    /// Whether the original is there. Only loading it checks the contents.
    pub fn holds(&self, file: &FileRef) -> bool {
        is_hash(&file.sha256)
            && self
                .0
                .join(&file.sha256)
                .symlink_metadata()
                .is_ok_and(|found| found.is_file() && found.len() == file.size)
    }

    pub fn encoded(&self, file: &FileRef) -> Result<Option<Arc<str>>, StoreError> {
        Ok(self
            .load(&file.sha256)?
            .map(|bytes| STANDARD.encode(bytes).into()))
    }

    /// Call before reading the journals that decide what stays.
    pub fn sweep(&self) -> Result<Option<Sweep<'_>>, StoreError> {
        self.begin(PATIENCE)
    }

    fn begin(&self, patience: Duration) -> Result<Option<Sweep<'_>>, StoreError> {
        if !self.exists() {
            return Ok(None);
        }
        Ok(Some(Sweep {
            _lock: self.lock(true, patience)?,
            vault: self,
        }))
    }

    /// Delete what an interrupted message or withdrawal left behind. Without
    /// a full view of the owner's journals nothing goes.
    pub fn recover(&self, db: &Sessions, owner: &Owner) -> Result<(), StoreError> {
        if !self.marked().map_err(unsure)? {
            return Ok(());
        }
        // Whoever is adding a file right now has a mark of its own.
        let Some(sweep) = self.begin(Duration::ZERO)? else {
            return Ok(());
        };
        let mut live = HashSet::new();
        for key in db.keys(owner)? {
            let path = db.path(&key);
            // The mark stays, so the opening after its recovery tries again.
            let Some(lines) = settled(&path, &key)? else {
                return Ok(());
            };
            live.extend(named(&lines)?);
            sweep.spare_tails(&path, &mut live)?;
        }
        sweep.finish(&live)
    }
}

impl Sweep<'_> {
    /// Say on disk that records are about to change, so that a crash before
    /// the end is noticed.
    pub fn announce(&self) -> Result<(), StoreError> {
        self.vault.mark().map(drop)
    }

    /// A saved tail can be the only record of a message.
    pub fn spare_tails(
        &self,
        journal: &Path,
        live: &mut HashSet<String>,
    ) -> Result<(), StoreError> {
        let tails = tails(journal).map_err(unsure)?;
        if tails.is_empty() {
            return Ok(());
        }
        let originals = self.originals().map_err(unsure)?;
        for (_, tail) in tails {
            let raw = fs::read(tail).map_err(unsure)?;
            let raw = String::from_utf8_lossy(&raw);
            live.extend(
                originals
                    .iter()
                    .filter(|sha256| raw.contains(*sha256))
                    .cloned(),
            );
        }
        Ok(())
    }

    fn originals(&self) -> io::Result<Vec<String>> {
        let mut names = Vec::new();
        for entry in fs::read_dir(&self.vault.0)? {
            if let Ok(name) = entry?.file_name().into_string()
                && is_hash(&name)
            {
                names.push(name);
            }
        }
        Ok(names)
    }

    /// Delete every original that is not live, then all marks. The caller has
    /// synced the records.
    pub fn finish(self, live: &HashSet<String>) -> Result<(), StoreError> {
        // Keep the marks until the last original is gone. They bring the next
        // opening here if this is cut off.
        let clear = |marks: bool| -> io::Result<()> {
            for entry in fs::read_dir(&self.vault.0)? {
                let entry = entry?;
                let name = entry.file_name();
                let name = name.to_string_lossy();
                let mark = name.starts_with(MARK);
                if *name != *LOCK && mark == marks && !live.contains(&*name) {
                    fs::remove_file(entry.path())?;
                }
            }
            sync_parent(&self.vault.0.join(LOCK))
        };
        clear(false).and_then(|()| clear(true)).map_err(unsure)
    }
}
