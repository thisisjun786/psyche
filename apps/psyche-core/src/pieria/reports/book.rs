// SPDX-License-Identifier: AGPL-3.0-only
//! Where the clock and the deliveries of one person are: in PostgreSQL for a folder
//! that is bound to it, and in a file beside the conversations otherwise.
use crate::{
    database::{self, Database},
    program::Failure,
    seat,
};
use psys_backend::{
    Restored,
    store::{Change, FileStore, Row, RowError, SharedStore, Store},
};
use psys_ledger_pg::{LedgerAttempts, PostgresSeat, backend::PgStore};
use psys_outlets::{BoxFuture, delivery::Attempts};
use std::{
    fs::{self, File},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};
use tokio::sync::OnceCell;

/// How long a move waits for a program that still uses the file.
const PATIENCE: Duration = Duration::from_secs(5);

struct Opened {
    store: PgStore,
    /// Keeps the managed server running.
    _database: Database,
}

/// It looks where the folder is at each call, because a conversation can bind the
/// folder while a gateway runs.
pub(crate) struct Book {
    sessions: PathBuf,
    name: String,
    files: SharedStore,
    attempts: Option<Arc<dyn Attempts>>,
    postgres: OnceCell<Opened>,
}

fn unsure(error: impl std::fmt::Display) -> RowError {
    RowError::Unsure(error.to_string())
}

impl Book {
    pub fn at(sessions: &Path, name: &str) -> Self {
        Self {
            sessions: sessions.into(),
            name: name.into(),
            files: SharedStore::at(sessions.join(name)),
            attempts: None,
            postgres: OnceCell::new(),
        }
    }

    pub fn with_attempts(mut self, attempts: Arc<dyn Attempts>) -> Self {
        self.attempts = Some(attempts);
        self
    }

    fn folder(&self) -> PathBuf {
        self.sessions.join(&self.name)
    }

    /// Grows with every change, so that a gateway sees one without asking PostgreSQL.
    fn changes(&self) -> PathBuf {
        self.folder().join("changes")
    }

    /// Differs once any program has committed something.
    pub fn stamp(&self) -> Option<(SystemTime, u64)> {
        if let Some(stamp) = self.files.stamp() {
            return Some(stamp);
        }
        // A restored folder has its rows in PostgreSQL and no note of a change yet.
        // Its binding stands in, so that a gateway looks once.
        let noted = fs::metadata(self.changes());
        let changes = noted.or_else(|_| fs::metadata(self.sessions.join(seat::MARKER)));
        let changes = changes.ok()?;
        Some((changes.modified().ok()?, changes.len()))
    }

    fn touch(&self) -> Result<(), RowError> {
        let mut folder = fs::DirBuilder::new();
        folder.recursive(true).mode(0o700);
        folder.create(self.folder()).map_err(unsure)?;
        let mut file = File::options();
        let file = file.create(true).append(true).mode(0o600);
        let mut file = file.open(self.changes()).map_err(unsure)?;
        file.write_all(b".").map_err(unsure)
    }

    async fn postgres(&self) -> Result<Option<&PgStore>, RowError> {
        if !seat::connected(&self.sessions) {
            return Ok(None);
        }
        let opened = self.postgres.get_or_try_init(|| self.open()).await?;
        Ok(Some(&opened.store))
    }

    async fn open(&self) -> Result<Opened, RowError> {
        let cause = |Failure(_, cause)| RowError::Unsure(cause);
        let setting = database::chosen().map_err(cause)?;
        let setting = setting.and_then(|setting| setting.into_string().ok());
        let setting = setting.ok_or_else(|| cause(seat::foreign()))?;
        let database = Database::open(&setting).await.map_err(cause)?;
        let config = Database::config(database.address()).map_err(cause)?;
        let binding = seat::binding(&self.sessions.join(seat::MARKER)).map_err(cause)?;
        let binding = binding.ok_or_else(|| cause(seat::foreign()))?;
        // The name of the seat keeps the folders of one database apart. Its token
        // proves that this is the database of the folder.
        let store = format!("{}/{}", binding.id, self.name);
        let proof = PostgresSeat::open_journal(config.clone(), Some(binding)).await;
        drop(proof.map_err(|_| cause(seat::foreign()))?);
        // The ledger outside knows the deliveries by the name they always had.
        let attempts = seat::recovery(true).map_err(cause)?;
        let attempts = attempts.map(|ledger| LedgerAttempts::new(ledger, &*self.name));
        let store = PgStore::open_as(config, &store, &Restored, attempts).await?;
        self.move_in(&store).await?;
        Ok(Opened {
            store,
            _database: database,
        })
    }

    /// Bring in what the file still has. A row that PostgreSQL already has is the
    /// later one: an earlier move saved it and ended before the file was put away.
    async fn move_in(&self, store: &PgStore) -> Result<(), RowError> {
        let folder = self.folder();
        let started = Instant::now();
        while folder.join("log.jsonl").try_exists().map_err(unsure)? {
            let file = match FileStore::open(&folder) {
                Ok(file) => file,
                Err(error) if started.elapsed() > PATIENCE => return Err(unsure(error)),
                Err(_) => {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    continue;
                }
            };
            let mut missing = vec![];
            for (key, row) in file.scan("").await? {
                if store.get(&key).await?.is_none() {
                    missing.push(Change {
                        key,
                        expect: 0,
                        body: Some(row.body),
                    });
                }
            }
            store.commit(missing).await?;
            self.touch()?;
            return file.retire().map_err(|error: io::Error| unsure(error));
        }
        Ok(())
    }
}

impl Store for Book {
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<Row>, RowError>> {
        Box::pin(async move {
            match self.postgres().await? {
                Some(store) => store.get(key).await,
                None => self.files.get(key).await,
            }
        })
    }

    fn scan<'a>(&'a self, prefix: &'a str) -> BoxFuture<'a, Result<Vec<(String, Row)>, RowError>> {
        Box::pin(async move {
            match self.postgres().await? {
                Some(store) => store.scan(prefix).await,
                None => self.files.scan(prefix).await,
            }
        })
    }

    fn commit(&self, changes: Vec<Change>) -> BoxFuture<'_, Result<(), RowError>> {
        Box::pin(async move {
            let Some(store) = self.postgres().await? else {
                return self.files.commit(changes).await;
            };
            // Once before, in case this program ends right after the commit.
            self.touch()?;
            store.commit(changes).await?;
            let _ = self.touch();
            Ok(())
        })
    }

    fn durable(&self) -> bool {
        true
    }

    fn attempts(&self) -> Option<&dyn Attempts> {
        self.attempts.as_deref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_restored_folder_is_looked_at_before_anything_changes() {
        let dir = tempfile::tempdir().unwrap();
        let book = Book::at(dir.path(), "reports-a");
        assert_eq!(book.stamp(), None, "files without a promise");
        let binding = psys_ledger_pg::Journal {
            id: "id".into(),
            token: "token".into(),
        };
        seat::publish(dir.path(), &binding).unwrap();
        let restored = book.stamp();
        assert!(restored.is_some());
        book.touch().unwrap();
        assert_ne!(book.stamp(), restored);
    }
}
