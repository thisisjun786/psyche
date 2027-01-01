// SPDX-License-Identifier: AGPL-3.0-only
//! Where the parts keep what must survive a restart.
//!
//! No part holds state of its own beside its store. A product can therefore hand
//! them a view of its own open database transaction. What they write then
//! commits or rolls back together with the product's journal.
use crate::{Error, again};
use psys_outlets::BoxFuture;
use serde::{Serialize, de::DeserializeOwned};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// 1 when the row is created, and one more with each change.
    pub version: u64,
    pub body: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub key: String,
    /// The version this change replaces. 0 means that there is no row yet.
    pub expect: u64,
    /// `None` removes the row.
    pub body: Option<String>,
}

impl Change {
    pub(crate) fn put(key: String, expect: u64, value: &impl Serialize) -> Result<Self, Error> {
        let body = serde_json::to_string(value).map_err(|_| Error::Damaged(key.clone()))?;
        Ok(Self {
            key,
            expect,
            body: Some(body),
        })
    }

    pub(crate) fn remove(key: String, expect: u64) -> Self {
        Self {
            key,
            expect,
            body: None,
        }
    }
}

/// A map of text to text with one atomic, durable change at a time.
pub trait Store: Send + Sync {
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<Row>, Error>>;
    /// Every row whose key starts with `prefix`, in the byte order of the keys.
    fn scan<'a>(&'a self, prefix: &'a str) -> BoxFuture<'a, Result<Vec<(String, Row)>, Error>>;
    /// Save all changes or none. Return [`Error::Conflict`] if any row has another
    /// version than expected, and [`Error::Unsure`] if the result is unknown.
    fn commit(&self, changes: Vec<Change>) -> BoxFuture<'_, Result<(), Error>>;
    /// Whether a commit that returned survives a crash. Answer `false` while an
    /// outer transaction is open, because a crash then takes the commit back.
    /// Nothing is sent outward through such a store.
    fn durable(&self) -> bool;
}

pub(crate) fn parse<T: DeserializeOwned>(key: &str, row: &Row) -> Result<T, Error> {
    serde_json::from_str(&row.body).map_err(|_| Error::Damaged(key.into()))
}

pub(crate) async fn read<T: DeserializeOwned>(
    store: &dyn Store,
    key: &str,
) -> Result<Option<(u64, T)>, Error> {
    let row = store.get(key).await?;
    row.map(|row| Ok((row.version, parse(key, &row)?)))
        .transpose()
}

/// Drop a row. One that is gone already is fine.
pub(crate) async fn clear(store: &dyn Store, key: &str) -> Result<(), Error> {
    let once = async || match store.get(key).await? {
        Some(row) => {
            let change = Change::remove(key.into(), row.version);
            store.commit(vec![change]).await
        }
        None => Ok(()),
    };
    again!(once())
}

pub(crate) async fn list<T: DeserializeOwned>(
    store: &dyn Store,
    prefix: &str,
) -> Result<Vec<(String, u64, T)>, Error> {
    let rows = store.scan(prefix).await?;
    rows.into_iter()
        .map(|(key, row)| {
            let value = parse(&key, &row)?;
            Ok((key, row.version, value))
        })
        .collect()
}

/// A store for one program on one computer: a folder with a log that is synced
/// on every commit and shortened as it grows.
pub struct FileStore(Mutex<Log>);

struct Log {
    rows: BTreeMap<String, Row>,
    file: File,
    path: PathBuf,
    lines: usize,
    /// A write failed, so memory and disk may differ until the next opening.
    broken: bool,
    _lock: File,
}

type Line = Vec<(String, u64, Option<String>)>;

/// The log may hold this many lines more than twice its rows.
const SLACK: usize = 1024;

fn private(options: &mut OpenOptions) -> &mut OpenOptions {
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(options, 0o600);
    options
}

impl FileStore {
    /// # Errors
    /// Fails if another program has the folder open or a saved line is unreadable.
    /// A last line that a crash cut short was never confirmed, and is dropped.
    pub fn open(folder: &Path) -> io::Result<Self> {
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.recursive(true).create(folder)?;
        let lock = private(File::options().create(true).truncate(false).write(true))
            .open(folder.join("lock"))?;
        lock.try_lock()
            .map_err(|_| io::Error::other("another program has this store open"))?;
        let path = folder.join("log.jsonl");
        let saved = match fs::read(&path) {
            Ok(saved) => saved,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(error),
        };
        let whole = saved.iter().rposition(|b| *b == b'\n').map_or(0, |n| n + 1);
        let mut rows = BTreeMap::new();
        for line in saved[..whole].split(|b| *b == b'\n') {
            if line.is_empty() {
                continue;
            }
            let line: Line = serde_json::from_slice(line)
                .map_err(|_| io::Error::other("the store holds an unreadable line"))?;
            for (key, version, body) in line {
                match body {
                    Some(body) => rows.insert(key, Row { version, body }),
                    None => rows.remove(&key),
                };
            }
        }
        let file = rewrite(&path, &rows)?;
        sync_folder(&path)?;
        Ok(Self(Mutex::new(Log {
            lines: rows.len(),
            rows,
            file,
            path,
            broken: false,
            _lock: lock,
        })))
    }

    fn with<T>(&self, f: impl FnOnce(&mut Log) -> Result<T, Error>) -> Result<T, Error> {
        let mut log = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if log.broken {
            return Err(Error::Unsure(
                "an earlier write failed. Open the store again".into(),
            ));
        }
        f(&mut log)
    }
}

/// Replace the log in one step and return it open at its end.
fn rewrite(path: &Path, rows: &BTreeMap<String, Row>) -> io::Result<File> {
    let fresh = path.with_extension("new");
    let mut file = private(File::options().create(true).truncate(true).write(true)).open(&fresh)?;
    let mut text = Vec::new();
    for (key, row) in rows {
        serde_json::to_writer(&mut text, &[(key, row.version, Some(&row.body))])?;
        text.push(b'\n');
    }
    file.write_all(&text)?;
    file.sync_all()?;
    fs::rename(&fresh, path)?;
    Ok(file)
}

fn sync_folder(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    File::open(path.parent().unwrap_or(Path::new(".")))?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

impl Log {
    fn commit(&mut self, changes: Vec<Change>) -> Result<(), Error> {
        let mut line: Line = Vec::with_capacity(changes.len());
        for change in changes {
            let now = self.rows.get(&change.key).map_or(0, |row| row.version);
            if now != change.expect || line.iter().any(|(key, ..)| *key == change.key) {
                return Err(Error::Conflict);
            }
            line.push((change.key, now + 1, change.body));
        }
        if line.is_empty() {
            return Ok(());
        }
        let mut text = serde_json::to_vec(&line).map_err(|e| Error::Unsure(e.to_string()))?;
        text.push(b'\n');
        let written = self
            .file
            .write_all(&text)
            .and_then(|()| self.file.sync_data());
        if let Err(error) = written {
            self.broken = true;
            return Err(Error::Unsure(error.kind().to_string()));
        }
        for (key, version, body) in line {
            match body {
                Some(body) => self.rows.insert(key, Row { version, body }),
                None => self.rows.remove(&key),
            };
        }
        self.lines += 1;
        if self.lines > 2 * self.rows.len() + SLACK
            && let Ok(file) = rewrite(&self.path, &self.rows)
        {
            self.file = file;
            self.lines = self.rows.len();
            // Without this a power cut could bring back the longer log, which
            // lacks every later commit.
            self.broken = sync_folder(&self.path).is_err();
        }
        Ok(())
    }
}

impl Store for FileStore {
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<Row>, Error>> {
        Box::pin(async move { self.with(|log| Ok(log.rows.get(key).cloned())) })
    }

    fn scan<'a>(&'a self, prefix: &'a str) -> BoxFuture<'a, Result<Vec<(String, Row)>, Error>> {
        Box::pin(async move {
            self.with(|log| {
                let from = log.rows.range(prefix.to_owned()..);
                let rows = from.take_while(|(key, _)| key.starts_with(prefix));
                Ok(rows.map(|(key, row)| (key.clone(), row.clone())).collect())
            })
        })
    }

    fn commit(&self, changes: Vec<Change>) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move { self.with(|log| log.commit(changes)) })
    }

    fn durable(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(key: &str, expect: u64, body: Option<&str>) -> Change {
        Change {
            key: key.into(),
            expect,
            body: body.map(Into::into),
        }
    }

    #[tokio::test]
    async fn a_commit_is_whole_and_survives_a_cut_line() {
        let dir = tempfile::tempdir().unwrap();
        let store = FileStore::open(dir.path()).unwrap();
        assert!(
            FileStore::open(dir.path()).is_err(),
            "one program at a time"
        );
        let both = vec![change("a", 0, Some("1")), change("b", 0, Some("1"))];
        store.commit(both).await.unwrap();
        let half = vec![change("a", 1, Some("2")), change("b", 0, Some("2"))];
        assert_eq!(store.commit(half).await, Err(Error::Conflict));
        assert_eq!(store.get("a").await.unwrap().unwrap().body, "1");
        drop(store);

        let log = dir.path().join("log.jsonl");
        let mut file = File::options().append(true).open(&log).unwrap();
        file.write_all(br#"[["a",2,"half"#).unwrap();
        drop(file);
        let store = FileStore::open(dir.path()).unwrap();
        assert_eq!(store.get("a").await.unwrap().unwrap().body, "1");
        store.commit(vec![change("a", 1, None)]).await.unwrap();
        drop(store);
        let store = FileStore::open(dir.path()).unwrap();
        assert_eq!(store.scan("").await.unwrap().len(), 1);
        drop(store);

        fs::write(&log, "{\n").unwrap();
        assert!(FileStore::open(dir.path()).is_err(), "damage is reported");
    }

    #[tokio::test]
    async fn the_log_shrinks_while_it_is_open() {
        let dir = tempfile::tempdir().unwrap();
        let store = FileStore::open(dir.path()).unwrap();
        let count = SLACK as u64 + 40;
        for version in 0..count {
            let body = version.to_string();
            store
                .commit(vec![change("a", version, Some(&body))])
                .await
                .unwrap();
        }
        let log = fs::read_to_string(dir.path().join("log.jsonl")).unwrap();
        assert!(log.lines().count() < 100);
        drop(store);
        let store = FileStore::open(dir.path()).unwrap();
        assert_eq!(store.get("a").await.unwrap().unwrap().version, count);
    }
}
