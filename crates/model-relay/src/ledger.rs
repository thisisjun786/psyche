// SPDX-License-Identifier: AGPL-3.0-only
//! Every attempt, on disk before it is sent and again when it ends.
//!
//! An attempt without an end after a restart stays unknown. Under a token cap it
//! keeps its reservation. The file holds public labels and counts only.
use crate::grant::{LONGEST_HOURS, TokenId, now_ms};
use psys_model::relay::{Record, State};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs::File,
    io::{self, BufRead, BufReader, Write},
    path::Path,
};

/// Long enough to outlive every token that could ask about an attempt.
const KEPT_MS: u64 = (LONGEST_HOURS + 24) * 3_600_000;
const FILE: &str = "attempts.jsonl";

#[derive(Clone, Serialize, Deserialize)]
struct Entry {
    token: TokenId,
    record: Record,
}

/// An ID belongs to one worker's run, also after its token was renewed.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Key {
    worker: String,
    run: String,
    attempt: String,
}

impl Key {
    pub fn new(worker: &str, run: &str, attempt: &str) -> Self {
        Self {
            worker: worker.to_owned(),
            run: run.to_owned(),
            attempt: attempt.to_owned(),
        }
    }

    fn of(record: &Record) -> Self {
        Self::new(&record.worker, &record.run, &record.attempt_id)
    }
}

#[derive(Default)]
struct Entries(HashMap<Key, Entry>);

impl Entries {
    /// Read whole lines. A torn last line was never confirmed to anybody.
    fn read(input: impl io::Read) -> io::Result<Self> {
        let mut entries = Self::default();
        let mut input = BufReader::new(input);
        let mut line = Vec::new();
        while input.read_until(b'\n', &mut line)? != 0 {
            if let Ok(entry) = serde_json::from_slice::<Entry>(&line) {
                entries.0.insert(Key::of(&entry.record), entry);
            }
            line.clear();
        }
        Ok(entries)
    }

    /// The reported tokens, and under a cap the reserved ones.
    fn spent(&self, token: &TokenId) -> u64 {
        let entries = self.0.values().filter(|entry| entry.token == *token);
        entries
            .map(|entry| entry.record.charged_tokens)
            .fold(0, u64::saturating_add)
    }
}

/// What every token used, for a person to read while the hub runs.
///
/// # Errors
/// Fails if the file exists but cannot be read.
pub fn spent(state: &Path) -> io::Result<impl Fn(&TokenId) -> u64> {
    let entries = match File::open(state.join(FILE)) {
        Ok(file) => Entries::read(file)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Entries::default(),
        Err(error) => return Err(error),
    };
    Ok(move |token: &TokenId| entries.spent(token))
}

pub(crate) struct Ledger {
    file: File,
    entries: Entries,
}

impl Ledger {
    /// Only one hub at a time may use the file.
    pub fn open(state: &Path) -> io::Result<Self> {
        let mut options = File::options();
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let path = state.join(FILE);
        let mut file = options.create(true).read(true).append(true).open(path)?;
        file.try_lock().map_err(|_| {
            io::Error::new(io::ErrorKind::WouldBlock, "another hub uses this folder")
        })?;
        let mut entries = Entries::read(file.try_clone()?)?;
        // End a torn line, so that the next entry starts on its own.
        file.write_all(b"\n")?;
        let now = now_ms();
        for entry in entries.0.values_mut() {
            if entry.record.state == State::Running {
                entry.record.state = State::Unknown;
            }
        }
        let recent = |entry: &Entry| entry.record.sent_ms.saturating_add(KEPT_MS) > now;
        entries.0.retain(|_, entry| recent(entry));
        Ok(Self { file, entries })
    }

    pub fn get(&self, key: &Key) -> Option<&Record> {
        self.entries.0.get(key).map(|entry| &entry.record)
    }

    pub fn spent(&self, token: &TokenId) -> u64 {
        self.entries.spent(token)
    }

    pub fn running(&self, token: &TokenId) -> usize {
        let entries = self.entries.0.values();
        entries
            .filter(|entry| entry.token == *token && entry.record.state == State::Running)
            .count()
    }

    fn append(&mut self, entry: &Entry) -> io::Result<()> {
        let mut line = serde_json::to_vec(entry)?;
        line.push(b'\n');
        self.file.write_all(&line)?;
        self.file.sync_data()
    }

    /// Record an attempt before it is sent.
    pub fn start(&mut self, token: TokenId, record: Record) -> io::Result<()> {
        let now = now_ms();
        self.entries.0.retain(|_, entry| {
            entry.record.state == State::Running
                || entry.record.sent_ms.saturating_add(KEPT_MS) > now
        });
        let entry = Entry { token, record };
        self.append(&entry)?;
        self.entries.0.insert(Key::of(&entry.record), entry);
        Ok(())
    }

    /// Record how it ended. Without the disk the hub still knows it until a
    /// restart, which then finds the attempt unknown.
    pub fn end(&mut self, record: Record) -> io::Result<()> {
        let Some(entry) = self.entries.0.get_mut(&Key::of(&record)) else {
            return Ok(());
        };
        entry.record = record;
        let entry = entry.clone();
        self.append(&entry)
    }
}
