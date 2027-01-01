// SPDX-License-Identifier: AGPL-3.0-only
//! What was sent to another host, written down before it is sent.
//!
//! An act without an ending has an unknown outcome. Whoever wants to repeat it
//! has to ask the host first ([0004]). The file stays outside every backup, so
//! restoring an older database never forgets what already went out.
//!
//! [0004]: https://github.com/thisisjun786/psyche/blob/main/docs/decisions/0004-check-before-retry.md
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead as _, BufReader, Seek as _, Write as _};
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Push,
    OpenPull,
}

/// One outward act.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Act {
    pub kind: Kind,
    /// The repository there, without any login.
    pub place: String,
    /// The branch that moves, or the one that a pull request offers.
    pub branch: String,
    /// What was there before. For a pull request, the branch it goes into.
    pub before: Option<String>,
    pub commit: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ending {
    Happened,
    DidNotHappen,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Line {
    Begun { id: u64, act: Act },
    Ended { id: u64, how: Ending },
}

#[derive(Debug, thiserror::Error)]
pub enum JournalError {
    #[error("another program is talking to the outside host")]
    Busy,
    #[error("the journal of outward acts is damaged at line {0}")]
    Damaged(usize),
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// Held by one program at a time, until it is dropped.
#[derive(Debug)]
pub struct Journal {
    file: File,
    next: u64,
    open: BTreeMap<u64, Act>,
}

impl Journal {
    /// # Errors
    /// Fails if another program holds it or a line cannot be read.
    pub fn open(path: &Path) -> Result<Self, JournalError> {
        let parent = path.parent().unwrap_or(Path::new("."));
        fs::create_dir_all(parent)?;
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)?;
        match file.try_lock() {
            Ok(()) => {}
            Err(fs::TryLockError::WouldBlock) => return Err(JournalError::Busy),
            Err(fs::TryLockError::Error(error)) => return Err(error.into()),
        }
        let (mut next, mut open, mut whole) = (1, BTreeMap::new(), 0);
        let mut reader = BufReader::new(&file);
        let mut text = Vec::new();
        for number in 1.. {
            text.clear();
            let read = reader.read_until(b'\n', &mut text)?;
            // A line without its end was never confirmed, so nothing followed it.
            if read == 0 || !text.ends_with(b"\n") {
                break;
            }
            whole += read as u64;
            match serde_json::from_slice(&text).map_err(|_| JournalError::Damaged(number))? {
                Line::Begun { id, act } => {
                    next = next.max(id + 1);
                    open.insert(id, act);
                }
                Line::Ended { id, .. } => drop(open.remove(&id)),
            }
        }
        drop(reader);
        file.set_len(whole)?;
        file.seek(io::SeekFrom::End(0))?;
        file.sync_all()?;
        File::open(parent)?.sync_all()?;
        Ok(Self { file, next, open })
    }

    fn append(&mut self, line: &Line) -> Result<(), JournalError> {
        let mut text = serde_json::to_vec(line).map_err(io::Error::from)?;
        text.push(b'\n');
        self.file.write_all(&text)?;
        self.file.sync_all()?;
        Ok(())
    }

    /// Write `act` down. Send it only after this returned.
    ///
    /// # Errors
    /// Fails if the disk does not confirm the line. Then send nothing.
    pub fn begin(&mut self, act: Act) -> Result<u64, JournalError> {
        let id = self.next;
        let line = Line::Begun { id, act };
        self.append(&line)?;
        self.next += 1;
        if let Line::Begun { act, .. } = line {
            self.open.insert(id, act);
        }
        Ok(id)
    }

    /// # Errors
    /// Fails if the disk does not confirm the line. The act then stays open.
    pub fn end(&mut self, id: u64, how: Ending) -> Result<(), JournalError> {
        self.append(&Line::Ended { id, how })?;
        self.open.remove(&id);
        Ok(())
    }

    /// Acts at `place` whose outcome nobody knows yet.
    #[must_use]
    pub fn unsettled(&self, place: &str) -> Vec<(u64, Act)> {
        let here = self.open.iter().filter(|(_, act)| act.place == place);
        here.map(|(id, act)| (*id, act.clone())).collect()
    }
}

impl Drop for Journal {
    fn drop(&mut self) {
        // A program being started can hold a copy of the open file for a moment.
        let _ = self.file.unlock();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn act(branch: &str) -> Act {
        Act {
            kind: Kind::Push,
            place: "host/repo".into(),
            branch: branch.into(),
            before: None,
            commit: "1".repeat(40),
        }
    }

    #[test]
    fn an_act_without_an_ending_outlives_a_crash_and_half_a_line_does_not() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("deep/outward.jsonl");
        let mut journal = Journal::open(&path).unwrap();
        assert!(matches!(Journal::open(&path), Err(JournalError::Busy)));
        let first = journal.begin(act("one")).unwrap();
        let second = journal.begin(act("two")).unwrap();
        journal.end(first, Ending::Happened).unwrap();
        drop(journal);
        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(br#"{"begun":{"id":3,"#).unwrap();
        drop(file);
        let mut journal = Journal::open(&path).unwrap();
        assert_eq!(journal.unsettled("host/repo"), [(second, act("two"))]);
        assert!(journal.unsettled("host/other").is_empty());
        assert_eq!(journal.begin(act("three")).unwrap(), 3);
        drop(journal);
        assert_eq!(
            Journal::open(&path).unwrap().unsettled("host/repo").len(),
            2
        );
        fs::write(&path, "nonsense\n").unwrap();
        assert!(matches!(
            Journal::open(&path),
            Err(JournalError::Damaged(1))
        ));
    }
}
