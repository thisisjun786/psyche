// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use crate::identity;
use psyche_outlets::{BoxFuture, Store, store::{Opened, StoreError, Writer}};
use psyche_types::{Json, SessionKey};
use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Seek, Write};
use std::path::Path;
use std::sync::{Mutex, atomic::{AtomicU64, Ordering}};

#[derive(Deserialize)]
struct Version {
    #[serde(alias = "version")]
    v: u32,
}

#[derive(Deserialize)]
struct Batch {
    seq: u64,
    session: Value,
    lines: Vec<String>,
}

/// Each handle owns the exclusive OS lock from the first open until drop.
pub struct FileStore(Mutex<Journal>);

struct Journal {
    file: File,
    locked: bool,
    key: Option<SessionKey>,
    fence: Option<u64>,
    after: u64,
}

fn unsure(error: impl ToString) -> StoreError {
    StoreError::Unsure(error.to_string())
}

impl FileStore {
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        let mut options = File::options();
        options.create(true).read(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        Ok(Self(Mutex::new(Journal {
            file: options.open(path)?,
            locked: false,
            key: None,
            fence: None,
            after: 0,
        })))
    }
}

impl Journal {
    fn open(&mut self, key: SessionKey) -> Result<Opened, StoreError> {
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
        let expected = identity(&key);
        let mut reader = BufReader::new(&self.file);
        let mut lines = Vec::new();
        let mut buf = Vec::new();
        let mut offset = 0;
        let torn = loop {
            buf.clear();
            let len = reader.read_until(b'\n', &mut buf).map_err(unsure)?;
            if len == 0 { break false; }
            let version = serde_json::from_slice::<Version>(&buf);
            if let Ok(Version { v: version @ 2.. }) = version {
                return Err(StoreError::Newer { version });
            }
            if !buf.ends_with(b"\n") {
                self.file.set_len(offset).map_err(unsure)?;
                break true;
            }
            let seq = lines.len() as u64 + 1;
            let damaged = StoreError::Damaged { seq };
            if !matches!(version, Ok(Version { v: 1 })) { return Err(damaged); }
            let batch: Batch = serde_json::from_slice(&buf).map_err(|_| damaged.clone())?;
            if batch.seq != seq || batch.lines.is_empty() {
                return Err(damaged);
            }
            if batch.session != expected {
                return Err(if lines.is_empty() { StoreError::Taken } else { damaged });
            }
            for text in batch.lines {
                serde_json::from_str::<&RawValue>(&text).map_err(|_| StoreError::Damaged { seq: lines.len() as u64 + 1 })?;
                lines.push(Json(text));
            }
            offset += len as u64;
        };
        // Reestablish durability even after a previous sync returned Unsure.
        self.file.sync_all().map_err(unsure)?;
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let fence = NEXT.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .map_err(|_| unsure("writer identifiers exhausted"))?;
        self.key = Some(key.clone());
        self.fence = Some(fence);
        self.after = lines.len() as u64;
        Ok(Opened { writer: Writer::issue(key, fence), lines, torn })
    }

    fn append(&mut self, writer: &Writer, after: u64, lines: &[Json]) -> Result<u64, StoreError> {
        if self.fence != Some(writer.fence()) || self.key.as_ref() != Some(writer.key()) || after != self.after {
            return Err(StoreError::Taken);
        }
        if lines.is_empty() { return Ok(after); }
        // Until the sync succeeds any failure invalidates this writer.
        self.fence = None;
        let end = after.checked_add(lines.len() as u64).ok_or_else(|| unsure("sequence exhausted"))?;
        for line in lines {
            serde_json::from_str::<&RawValue>(&line.0).map_err(unsure)?;
        }
        // One physical line commits the whole batch. Escaped strings preserve
        // every input byte, even line breaks between JSON tokens.
        let batch = json!({
            "v": 1,
            "seq": after + 1,
            "session": identity(writer.key()),
            "lines": lines.iter().map(|line| line.0.as_str()).collect::<Vec<_>>(),
        });
        let mut bytes = serde_json::to_vec(&batch).map_err(unsure)?;
        bytes.push(b'\n');
        self.file.write_all(&bytes).map_err(unsure)?;
        self.file.sync_all().map_err(unsure)?;
        self.after = end;
        self.fence = Some(writer.fence());
        Ok(end)
    }
}

impl Store for FileStore {
    fn open(&self, key: SessionKey) -> BoxFuture<'_, Result<Opened, StoreError>> {
        Box::pin(async move { self.0.lock().map_err(unsure)?.open(key) })
    }

    fn append<'a>(&'a self, writer: &'a mut Writer, after: u64, lines: &'a [Json]) -> BoxFuture<'a, Result<u64, StoreError>> {
        Box::pin(async move { self.0.lock().map_err(unsure)?.append(writer, after, lines) })
    }
}
