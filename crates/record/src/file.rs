// SPDX-License-Identifier: AGPL-3.0-only
use crate::identity;
use psys_outlets::{
    BoxFuture, Store,
    store::{Opened, StoreError, Writer},
};
use psys_types::{Json, SessionKey};
use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, Write};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};

#[cfg(unix)]
mod backup;
#[cfg(unix)]
pub use backup::JournalBackup;
mod originals;
mod pool;
mod purge;

#[derive(Deserialize)]
struct Version {
    #[serde(alias = "version")]
    v: u32,
}

#[derive(Deserialize)]
struct Batch {
    #[serde(alias = "version")]
    v: u32,
    seq: u64,
    session: Value,
    lines: Vec<String>,
}

/// Each handle owns the exclusive OS lock from the first open until drop.
pub struct FileStore(Arc<Mutex<Journal>>);

// A child between fork and exec can retain the descriptor after drop.
pub(crate) struct DirectoryLock(pub(crate) File);

impl Drop for DirectoryLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

struct Journal {
    file: File,
    directory: Option<crate::Sessions>,
    root_guard: Option<DirectoryLock>,
    path: PathBuf,
    #[cfg(unix)]
    file_id: (u64, u64),
    locked: bool,
    key: Option<SessionKey>,
    fence: Option<u64>,
    after: u64,
}

pub(crate) fn unsure(error: impl ToString) -> StoreError {
    StoreError::Unsure(error.to_string())
}

pub(crate) fn sync_parent(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        File::open(parent)?.sync_all()?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

// The last member covers the exact original JSON object, including its closing
// brace. Never parse and reserialize to verify a line.
const CHECKSUM: &[u8] = b",\"sha256\":\"";

fn checksum(payload: &[u8]) -> [u8; 64] {
    let digest = Sha256::new()
        .chain_update(payload)
        .chain_update(b"}")
        .finalize();
    let mut hex = [0; 64];
    for (pair, byte) in hex.as_chunks_mut::<2>().0.iter_mut().zip(digest) {
        const DIGITS: &[u8] = b"0123456789abcdef";
        pair[0] = DIGITS[usize::from(byte >> 4)];
        pair[1] = DIGITS[usize::from(byte & 15)];
    }
    hex
}

fn verified(line: &[u8]) -> bool {
    let Some(body) = line.strip_suffix(b"\"}") else {
        return false;
    };
    let Some(end) = body.len().checked_sub(64) else {
        return false;
    };
    let (prefix, hex) = body.split_at(end);
    let Some(payload) = prefix.strip_suffix(CHECKSUM) else {
        return false;
    };
    hex == checksum(payload)
}

const MISSING: &str = "Session file was deleted or moved. Saving stopped.";
const REPLACED: &str = "Session file was replaced. Saving stopped.";

impl FileStore {
    /// Fixed diagnostics callers can show without exposing arbitrary I/O details.
    pub fn path_message(error: &StoreError) -> Option<&'static str> {
        let StoreError::Unsure(reason) = error else {
            return None;
        };
        match reason.as_str() {
            MISSING => Some(MISSING),
            REPLACED => Some(REPLACED),
            _ => None,
        }
    }

    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        Self::options(path.as_ref(), true, false)
    }
    pub(super) fn options(path: &Path, create: bool, exclusive: bool) -> io::Result<Self> {
        let mut options = File::options();
        options
            .create(create)
            .create_new(exclusive)
            .read(true)
            .append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let path = std::path::absolute(path)?;
        let file = options.open(&path)?;
        #[cfg(unix)]
        let file_id = {
            use std::os::unix::fs::PermissionsExt;
            // Creation mode does not apply to existing journals. Restrict the
            // descriptor we opened, without granting any additional access.
            let metadata = file.metadata()?;
            let mode = metadata.permissions().mode();
            if mode & 0o077 != 0 {
                file.set_permissions(std::fs::Permissions::from_mode(mode & 0o600))?;
                file.sync_all()?;
            }
            (metadata.dev(), metadata.ino())
        };
        // Another opener may have created the entry without syncing it yet.
        sync_parent(&path)?;
        Ok(Self(Arc::new(Mutex::new(Journal {
            file,
            directory: None,
            root_guard: None,
            path,
            #[cfg(unix)]
            file_id,
            locked: false,
            key: None,
            fence: None,
            after: 0,
        }))))
    }
}

impl Drop for Journal {
    fn drop(&mut self) {
        // Fork can temporarily duplicate the descriptor before exec closes it.
        // End our lock explicitly so that a normal close permits immediate reopen.
        if self.locked {
            let _ = self.file.unlock();
        }
    }
}

/// Discover saved tails under the writer lock. A short write during
/// recovery cannot supersede an earlier, possibly confirmed batch.
pub(crate) fn tails(path: &Path) -> io::Result<Vec<(u64, PathBuf)>> {
    let mut prefix = path.file_name().unwrap().to_owned();
    prefix.push(".torn.");
    let mut tails = Vec::new();
    for child in std::fs::read_dir(path.parent().unwrap())? {
        let child = child?;
        let name = child.file_name();
        if let Some(bytes) = name
            .as_encoded_bytes()
            .strip_prefix(prefix.as_encoded_bytes())
            && let Ok(digits) = std::str::from_utf8(bytes)
            && let Ok(id) = digits.parse::<u64>()
            && digits == id.to_string()
        {
            tails.push((id, child.path()));
        }
    }
    tails.sort_unstable_by_key(|(id, _)| *id);
    Ok(tails)
}

impl Journal {
    // A locked descriptor can outlive its directory entry. Check both before
    // touching the journal and after the sync, before acknowledging success.
    fn verify_path(&self) -> io::Result<()> {
        match std::fs::metadata(&self.path) {
            #[cfg(unix)]
            Ok(found) if (found.dev(), found.ino()) != self.file_id => {
                Err(io::Error::other(REPLACED))
            }
            Ok(_) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Err(io::Error::other(MISSING)),
            Err(e) => Err(io::Error::other(format!(
                "Cannot verify the session file. Saving stopped. {e}"
            ))),
        }
    }

    fn check_path(&mut self) -> Result<(), StoreError> {
        self.verify_path().map_err(|e| {
            self.fence = None;
            unsure(e)
        })
    }

    fn doubtful_tail(&self) -> io::Result<Option<u64>> {
        for (id, path) in tails(&self.path)?.into_iter().rev() {
            let tail = std::fs::read(path)?;
            if tail.ends_with(b"\n")
                || verified(&tail)
                || tail.split_last().is_some_and(|(_, body)| verified(body))
            {
                return Ok(Some(id));
            }
        }
        Ok(None)
    }

    fn save_tail(&self, tail: &[u8], offset: u64) -> io::Result<()> {
        let mut options = File::options();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let first = match tails(&self.path)?.last() {
            Some((n, _)) => n
                .checked_add(1)
                .ok_or_else(|| io::Error::other("tail numbers exhausted"))?,
            None => 0,
        };
        for id in first..=u64::MAX {
            let mut path = self.path.as_os_str().to_owned();
            path.push(format!(".torn.{id}"));
            self.verify_path()?;
            let mut copy = match options.open(&path) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                result => result?,
            };
            copy.write_all(tail)?;
            copy.sync_all()?;
            sync_parent(&self.path)?;
            self.verify_path()?;
            return self.file.set_len(offset);
        }
        Err(io::Error::other("tail numbers exhausted"))
    }

    fn open(&mut self, key: SessionKey) -> Result<Opened, StoreError> {
        self.check_path()?;
        if self.key.as_ref().is_some_and(|prior| prior != &key) {
            return Err(StoreError::Taken);
        }
        if !self.locked {
            self.file.try_lock().map_err(|e| match e {
                std::fs::TryLockError::WouldBlock => StoreError::Taken,
                std::fs::TryLockError::Error(e) => unsure(e),
            })?;
            self.locked = true;
        }
        self.fence = None;
        self.file.rewind().map_err(unsure)?;
        let (lines, torn) = scan(&self.file, &key, Some(self), None)?;
        // Reestablish durability even after a previous sync returned Unsure.
        self.file.sync_all().map_err(unsure)?;
        let doubtful_tail = self.doubtful_tail().map_err(unsure)?;
        self.check_path()?;
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let fence = NEXT
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .map_err(|_| unsure("writer identifiers exhausted"))?;
        self.key = Some(key.clone());
        self.fence = Some(fence);
        self.after = lines.len() as u64;
        if let Some(db) = &self.directory {
            // A failure leaves an original too many and its mark, so the next
            // opening tries again. This session does not depend on it.
            let _ = crate::files::Vault::beside(&self.path).recover(db, &key.owner);
        }
        Ok(Opened {
            writer: Writer::issue(key, fence).with_doubtful_tail(doubtful_tail),
            lines,
            torn,
        })
    }
}

pub(crate) fn snapshot(path: &Path, key: &SessionKey) -> Result<Vec<Json>, StoreError> {
    Ok(read_only(path, key)?.0)
}

/// Like [`snapshot`], or `None` while the last line waits for recovery. That
/// line can be the only record of a message.
pub(crate) fn settled(path: &Path, key: &SessionKey) -> Result<Option<Vec<Json>>, StoreError> {
    let (lines, torn) = read_only(path, key)?;
    Ok((!torn).then_some(lines))
}

fn read_only(path: &Path, key: &SessionKey) -> Result<(Vec<Json>, bool), StoreError> {
    let file = File::open(path).map_err(unsure)?;
    let len = file.metadata().map_err(unsure)?.len();
    scan(file.take(len), key, None, None)
}

/// The first journal line, without reading past the batch that holds it.
pub(super) fn first_line(path: &Path, key: &SessionKey) -> Result<Option<Json>, StoreError> {
    let mut batch = Vec::new();
    let mut reader = BufReader::new(File::open(path).map_err(unsure)?);
    reader.read_until(b'\n', &mut batch).map_err(unsure)?;
    Ok(scan(&batch[..], key, None, None)?.0.into_iter().next())
}

fn scan(
    input: impl Read,
    key: &SessionKey,
    repair: Option<&Journal>,
    mut batches: Option<&mut Vec<usize>>,
) -> Result<(Vec<Json>, bool), StoreError> {
    let expected = identity(key);
    let mut reader = BufReader::new(input);
    let mut lines = Vec::new();
    let mut buf = Vec::new();
    let mut offset = 0;
    let torn = loop {
        buf.clear();
        let len = reader.read_until(b'\n', &mut buf).map_err(unsure)?;
        if len == 0 {
            break false;
        }
        if repair.is_none() && !buf.ends_with(b"\n") {
            break true;
        }
        let seq = lines.len() as u64 + 1;
        let damaged = StoreError::Damaged { seq };
        let line = buf.strip_suffix(b"\n").unwrap_or(&buf);
        let parsed = serde_json::from_slice::<Batch>(line);
        let version = match &parsed {
            Ok(batch) => Ok(batch.v),
            Err(_) => serde_json::from_slice::<Version>(&buf).map(|v| v.v),
        };
        if let Ok(version @ 2..) = version {
            return Err(StoreError::Newer { version });
        }
        if !verified(line) {
            if !reader.fill_buf().map_err(unsure)?.is_empty() {
                return Err(damaged);
            }
            repair
                .ok_or(damaged)?
                .save_tail(&buf, offset)
                .map_err(unsure)?;
            break true;
        }
        // A verified batch can expose a missing predecessor even when its
        // own terminating newline was lost. Check it before any repair.
        if !matches!(version, Ok(1)) {
            return Err(damaged);
        }
        let Ok(batch) = parsed else {
            return Err(damaged);
        };
        if batch.seq != seq || batch.lines.is_empty() {
            return Err(damaged);
        }
        if batch.session != expected {
            return Err(if lines.is_empty() {
                StoreError::Taken
            } else {
                damaged
            });
        }
        for (index, text) in batch.lines.iter().enumerate() {
            serde_json::from_str::<&RawValue>(text).map_err(|_| StoreError::Damaged {
                seq: seq + index as u64,
            })?;
        }
        if !buf.ends_with(b"\n") {
            repair
                .ok_or(damaged)?
                .save_tail(&buf, offset)
                .map_err(unsure)?;
            break true;
        }
        if let Some(sizes) = &mut batches {
            sizes.push(batch.lines.len());
        }
        lines.extend(batch.lines.into_iter().map(Json));
        offset += len as u64;
    };
    Ok((lines, torn))
}

impl Journal {
    fn append(
        &mut self,
        key: &SessionKey,
        fence: u64,
        after: u64,
        lines: &[Json],
    ) -> Result<u64, StoreError> {
        if self.fence != Some(fence) || self.key.as_ref() != Some(key) || after != self.after {
            return Err(StoreError::Taken);
        }
        self.check_path()?;
        if lines.is_empty() {
            return Ok(after);
        }
        // Until the sync succeeds any failure invalidates this writer.
        self.fence = None;
        let end = after
            .checked_add(lines.len() as u64)
            .ok_or_else(|| unsure("sequence exhausted"))?;
        for line in lines {
            serde_json::from_str::<&RawValue>(&line.0).map_err(unsure)?;
        }
        let bytes = encode_batch(key, after, lines)?;
        self.file.write_all(&bytes).map_err(unsure)?;
        self.file.sync_all().map_err(unsure)?;
        self.check_path()?;
        self.after = end;
        self.fence = Some(fence);
        Ok(end)
    }
}

pub(super) fn encode_batch(
    key: &SessionKey,
    after: u64,
    lines: &[Json],
) -> Result<Vec<u8>, StoreError> {
    // One physical line commits the whole batch. Escaped strings preserve
    // every input byte, even line breaks between JSON tokens.
    let batch = json!({
        "v": 1,
        "seq": after + 1,
        "session": identity(key),
        "lines": lines.iter().map(|line| line.0.as_str()).collect::<Vec<_>>(),
    });
    let mut bytes = serde_json::to_vec(&batch).map_err(unsure)?;
    bytes.pop();
    let digest = checksum(&bytes);
    bytes.extend_from_slice(CHECKSUM);
    bytes.extend_from_slice(&digest);
    bytes.extend_from_slice(b"\"}\n");
    Ok(bytes)
}

impl Store for FileStore {
    fn open(&self, key: SessionKey) -> BoxFuture<'_, Result<Opened, StoreError>> {
        let purge = Arc::new(purge::Eraser(Arc::downgrade(&self.0)));
        let originals = Arc::new(originals::Shelf(Arc::downgrade(&self.0)));
        Box::pin(pool::run(self.0.clone(), move |journal| {
            let mut opened = journal.open(key)?;
            opened.writer = opened.writer.with_purge(purge);
            // A lone journal has no folder that belongs to its owner.
            if journal.directory.is_some() {
                opened.writer = opened.writer.with_files(originals);
            }
            Ok(opened)
        }))
    }

    fn append<'a>(
        &'a self,
        writer: &'a mut Writer,
        after: u64,
        lines: &'a [Json],
    ) -> BoxFuture<'a, Result<u64, StoreError>> {
        Box::pin(async move {
            let key = writer.key().clone();
            let fence = writer.fence();
            let lines = lines.to_vec();
            pool::run(self.0.clone(), move |journal| {
                journal.append(&key, fence, after, &lines)
            })
            .await
        })
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::{Refused, Session};
    use psys_permission::{Decision, Gate, Rules};
    use psys_types::{Act, Call, Kind, Owner, RunId};

    struct Permit;
    impl Rules for Permit {
        fn may(&self, _: &SessionKey, _: &Call, _: bool) -> Option<bool> {
            Some(true)
        }
    }

    #[tokio::test]
    async fn full_disk_stops_session_until_reopened() {
        let path = std::env::temp_dir().join(format!("psyche-full-{}.jsonl", std::process::id()));
        File::create_new(&path).unwrap();
        let key = SessionKey {
            owner: Owner::new("app", "p", "a").unwrap(),
            name: "s".into(),
        };
        let gate = Gate::new(Box::new(Permit));
        let mut session = Session::open(
            key.clone(),
            RunId(1),
            &gate,
            FileStore::open(&path).unwrap(),
        )
        .await
        .unwrap();
        session.note("durable").await.unwrap();
        let before = session.read().to_vec();
        let allow = |id| {
            let call = Call {
                act: Act {
                    id,
                    rev: 1,
                    kind: Kind::Read,
                },
                tool: "read".into(),
                args: "a".into(),
            };
            let Decision::Allowed(token) = gate.decide(&key, RunId(1), call, None) else {
                unreachable!()
            };
            token
        };
        // Keep the actual journal locked while the write hits a real ENOSPC.
        let full = File::options().write(true).open("/dev/full").unwrap();
        let journal = std::mem::replace(&mut session.store.0.lock().unwrap().file, full);
        assert!(matches!(
            session.begin(vec![allow(1), allow(2)]).await,
            Err(Refused::Store(StoreError::Unsure(_)))
        ));
        session.store.0.lock().unwrap().file = journal;
        assert!(matches!(
            session.note("must stop").await,
            Err(StoreError::Unsure(_))
        ));
        drop(session);
        let mut reopened = Session::open(key, RunId(1), &gate, FileStore::open(&path).unwrap())
            .await
            .unwrap();
        assert_eq!(reopened.read(), before);
        reopened.note("resumed").await.unwrap();
        drop(reopened);
        std::fs::remove_file(path).unwrap();
    }
}

#[cfg(test)]
mod executor_tests {
    use super::*;
    use psys_types::Owner;
    use std::{sync::mpsc, thread, time::Duration};

    // Hold the same mutex as a slow scan or sync. Only another task on this
    // single-threaded executor can release it before the watchdog expires.
    async fn while_busy<T>(store: &FileStore, operation: impl Future<Output = T>) -> T {
        let (locked, ready) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let other = store.0.clone();
        let holder = thread::spawn(move || {
            let _journal = other.lock().unwrap();
            locked.send(()).unwrap();
            wait.recv_timeout(Duration::from_secs(2))
        });
        ready.recv().unwrap();
        let progress = tokio::spawn(async move { release.send(()) });
        let result = operation.await;
        assert_eq!(holder.join().unwrap(), Ok(()), "the executor stalled");
        progress.await.unwrap().unwrap();
        result
    }

    #[test]
    fn repair_skips_a_journal_moved_after_the_scan_started() {
        let path = std::env::temp_dir().join(format!("psyche-repair-{}.jsonl", std::process::id()));
        let moved = path.with_extension("moved");
        let store = FileStore::options(&path, true, true).unwrap();
        std::fs::write(&path, b"partial").unwrap();
        std::fs::rename(&path, &moved).unwrap();
        let result = store.0.lock().unwrap().save_tail(b"partial", 0);
        let bytes = std::fs::read(&moved).unwrap();
        std::fs::remove_file(&moved).unwrap();
        let backup = path.with_extension("jsonl.torn.0");
        let created = backup.exists();
        if created {
            std::fs::remove_file(backup).unwrap();
        }
        assert!(result.is_err());
        assert_eq!(bytes, b"partial");
        assert!(!created);
    }

    #[tokio::test]
    async fn abandoned_open_cannot_fence_a_live_writer_after_waiting_for_the_lock() {
        use std::task::{Context, Waker};
        let path = std::env::temp_dir().join(format!("psyche-cancel-{}.jsonl", std::process::id()));
        let store = FileStore::options(&path, true, true).unwrap();
        let key = SessionKey {
            owner: Owner::new("app", "p", "a").unwrap(),
            name: "s".into(),
        };
        let mut writer = store.open(key.clone()).await.unwrap().writer;
        {
            let _guard = store.0.lock().unwrap();
            let mut pending = store.open(key);
            assert!(
                pending
                    .as_mut()
                    .poll(&mut Context::from_waker(Waker::noop()))
                    .is_pending()
            );
        }
        // Wait for the queued job to release its journal reference.
        let until = std::time::Instant::now() + Duration::from_secs(2);
        while Arc::strong_count(&store.0) > 1 {
            assert!(std::time::Instant::now() < until);
            tokio::task::yield_now().await;
        }
        let written = store.append(&mut writer, 0, &[Json("1".into())]).await;
        drop(store);
        std::fs::remove_file(path).unwrap();
        assert_eq!(written, Ok(1));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn busy_journal_leaves_executor_free_during_open_and_append() {
        let path = std::env::temp_dir().join(format!("psyche-busy-{}.jsonl", std::process::id()));
        let store = FileStore::options(&path, true, true).unwrap();
        let key = SessionKey {
            owner: Owner::new("app", "p", "a").unwrap(),
            name: "s".into(),
        };
        let mut writer = while_busy(&store, store.open(key.clone()))
            .await
            .unwrap()
            .writer;
        let lines = [Json("42".into())];
        assert_eq!(
            while_busy(&store, store.append(&mut writer, 0, &lines)).await,
            Ok(1)
        );
        assert_eq!(store.open(key).await.unwrap().lines, lines);
        drop(store);
        std::fs::remove_file(path).unwrap();
    }
}
