// SPDX-License-Identifier: AGPL-3.0-only
//! Originals of attached files and of those a tool returned, one folder for each owner. A journal names
//! them by hash. The records of an owner decide which ones stay, so a crash
//! can leave an original too many but never a record without its original.
use crate::{
    Sessions, codec,
    file::{DirectoryLock, private, settled, sync_parent, tails, unsure},
    sessions::Temporary,
};
use base64::{Engine, engine::general_purpose};
use psys_outlets::store::{Hold, StoreError};
use psys_types::{Entry, FileRef, Json, Message, Owner};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{self, Read, Write},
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

pub(crate) fn hex(digest: impl AsRef<[u8]>) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let nibbles = digest.as_ref().iter().flat_map(|b| [b >> 4, b & 15]);
    nibbles.map(|n| DIGITS[usize::from(n)] as char).collect()
}

pub(crate) fn hash(bytes: &[u8]) -> String {
    hex(Sha256::digest(bytes))
}

/// The standard alphabet with padding, on whatever this processor offers.
pub(crate) fn base64() -> impl Engine {
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    return base64::engine::Simd::standard(general_purpose::PAD);
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    general_purpose::STANDARD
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

/// A process number can come back after a crash, so the time is part of it.
pub(crate) fn unique(prefix: &str) -> String {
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

/// Hand over a file part by part and return its hash. Parts fit the cache of a
/// processor, and each encodes to Base64 without padding, except the last.
fn read(file: File, mut each: impl FnMut(&[u8])) -> io::Result<String> {
    const PART: usize = 48 << 10;
    let mut digest = Sha256::new();
    let mut part = Vec::with_capacity(PART);
    loop {
        part.clear();
        (&file).take(PART as u64).read_to_end(&mut part)?;
        digest.update(&part);
        each(&part);
        // A file that grows meanwhile gets no second last part.
        if part.len() < PART {
            return Ok(hex(digest.finalize()));
        }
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
        let mut options = private();
        options.read(true).append(true).create(true);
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
        private()
            .create_new(true)
            .write(true)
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
        // The same file again. Replace one that no longer matches its name.
        if let Some(mut file) = self.open(sha256)? {
            let mut old = Vec::new();
            file.read_to_end(&mut old)?;
            if old == bytes {
                return Ok(());
            }
        }
        let path = self.0.join(sha256);
        let temp = Temporary(self.0.join(unique(".writing")));
        let mut file = private().create_new(true).write(true).open(&temp.0)?;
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

    fn open(&self, sha256: &str) -> io::Result<Option<File>> {
        if !is_hash(sha256) {
            return Ok(None);
        }
        let path = self.0.join(sha256);
        match path.symlink_metadata() {
            Ok(found) if found.is_file() => File::open(path).map(Some),
            Ok(_) => Ok(None),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// The original in Base64, or `None` if it is gone or no longer matches
    /// its hash. Encode while reading, so that only one copy is in memory.
    pub fn encoded(&self, sha256: &str) -> Result<Option<String>, StoreError> {
        let Some(file) = self.open(sha256).map_err(unsure)? else {
            return Ok(None);
        };
        let size = file.metadata().map_err(unsure)?.len() as usize;
        let mut text = String::with_capacity(size.div_ceil(3) * 4);
        let engine = base64();
        let found = read(file, |part| engine.encode_string(part, &mut text)).map_err(unsure)?;
        Ok((found == sha256).then_some(text))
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

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        /// Around the ends of the parts, against encoding it all at once.
        #[test]
        fn a_streamed_original_is_exact_and_one_changed_byte_refuses_it(
            parts in 0..3usize, around in 0..9usize, seed: u8, at: prop::sample::Index, change in 0..3u8,
        ) {
            let size = (parts * (48 << 10) + around).saturating_sub(4);
            let bytes: Vec<u8> = (0..size).map(|n| (n * 31) as u8 ^ seed).collect();
            let root = tempfile::tempdir().unwrap();
            let vault = Vault(root.path().join("files"));
            let sha256 = hash(&bytes);
            vault.put(&[(sha256.clone(), bytes.clone().into())]).unwrap().commit();
            let whole = general_purpose::STANDARD.encode(&bytes);
            prop_assert_eq!(vault.encoded(&sha256).unwrap(), Some(whole.clone()));

            let mut other = bytes.clone();
            match change {
                0 => other.push(seed),
                _ if bytes.is_empty() => other.push(0),
                1 => other.truncate(at.index(size)),
                _ => other[at.index(size)] ^= 1 << (seed % 8),
            }
            fs::write(vault.0.join(&sha256), &other).unwrap();
            prop_assert_eq!(vault.encoded(&sha256).unwrap(), None);
            // The same file once more repairs it.
            vault.put(&[(sha256.clone(), bytes.into())]).unwrap().commit();
            prop_assert_eq!(vault.encoded(&sha256).unwrap(), Some(whole));
        }
    }
}
