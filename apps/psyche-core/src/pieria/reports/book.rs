// SPDX-License-Identifier: AGPL-3.0-only
//! Where the clock, the deliveries and the scenarios of one person are: in PostgreSQL for
//! a folder that is bound to it, and in a file beside the conversations otherwise.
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
use psys_storage::recovery::Ledger;
use std::{
    fs::{self, File},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};
use tokio::sync::OnceCell;
use tokio_postgres::Config;

/// How long a move waits for a program that still uses the file.
const PATIENCE: Duration = Duration::from_secs(5);

struct Opened {
    store: PgStore,
    /// Keeps the managed server running.
    _database: Database,
}

/// Where the rows are for one call.
enum Place<'a> {
    /// Held until the call is over, so the rows cannot move meanwhile.
    Files(FileStore),
    Postgres(&'a PgStore),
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

    /// The same rows, for one look that leaves no connection behind.
    pub fn apart(&self) -> Self {
        Self::at(&self.sessions, &self.name)
    }

    pub fn with_attempts(mut self, attempts: Arc<dyn Attempts>) -> Self {
        self.attempts = Some(attempts);
        self
    }

    pub(super) fn folder(&self) -> PathBuf {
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
        touch(&self.folder())
    }

    async fn place(&self) -> Result<Place<'_>, RowError> {
        let bound = || seat::connected(&self.sessions);
        if !bound()
            && let Some(file) = self.files.hold(bound)?
        {
            return Ok(Place::Files(file));
        }
        let opened = self.postgres.get_or_try_init(|| self.open()).await?;
        Ok(Place::Postgres(&opened.store))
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
        // The token proves that this is the database of the folder.
        let id = binding.id.clone();
        let proof = PostgresSeat::open_journal(config.clone(), Some(binding)).await;
        drop(proof.map_err(|_| cause(seat::foreign()))?);
        let ledger = seat::deliveries(true).map_err(cause)?;
        let store = open(&self.sessions, &self.name, config, &id, ledger).await?;
        Ok(Opened {
            store,
            _database: database,
        })
    }
}

/// The rows of one person in a bound folder, with those its file still had.
async fn open(
    sessions: &Path,
    name: &str,
    config: Config,
    seat: &str,
    ledger: Option<Ledger>,
) -> Result<PgStore, RowError> {
    // The name of the seat keeps the folders of one database apart. The ledger
    // outside knows the deliveries by the name they always had.
    let attempts = ledger.map(|ledger| LedgerAttempts::new(ledger, name));
    let store = PgStore::open_as(config, &format!("{seat}/{name}"), &Restored, attempts).await?;
    let folder = sessions.join(name);
    move_in(&folder, &store).await?;
    Ok(store)
}

/// What [`Scenarios`](crate::scenarios::Scenarios) names its folder with.
pub(crate) const SCENARIOS: &str = "scenarios-";
/// The runs are apart from the clock of the scenarios, in a folder inside theirs.
pub(crate) const RUNS: &str = "runs";

/// The stores that are still in files, by the names of their folders.
pub(crate) fn waiting(sessions: &Path) -> io::Result<Vec<String>> {
    let mut names = vec![];
    let filled = |name: &str| {
        let log = fs::metadata(sessions.join(name).join("log.jsonl"));
        log.is_ok_and(|log| log.len() > 0)
    };
    for entry in fs::read_dir(sessions)? {
        let name = entry?.file_name().into_string().unwrap_or_default();
        let runs = name
            .starts_with(SCENARIOS)
            .then(|| format!("{name}/{RUNS}"));
        let own = (runs.is_some() || name.starts_with("reports-")).then_some(name);
        names.extend(own.into_iter().chain(runs).filter(|name| filled(name)));
    }
    Ok(names)
}

/// Move the reports and scenarios of everyone into the database that the folder is bound
/// to, so that a backup of it has them all.
pub(crate) async fn move_all(
    sessions: &Path,
    config: &Config,
    seat: &str,
    ledger: Option<&Ledger>,
) -> Result<(), RowError> {
    for name in waiting(sessions).map_err(unsure)? {
        open(sessions, &name, config.clone(), seat, ledger.cloned()).await?;
    }
    Ok(())
}

/// Bring in what the file still has. A row that PostgreSQL already has is the later
/// one: an earlier move saved it and ended before the file was put away.
///
/// The lock is taken even without a file. A program that found the folder unbound can
/// be about to write its first row.
async fn move_in(folder: &Path, store: &PgStore) -> Result<(), RowError> {
    let started = Instant::now();
    let file = loop {
        match FileStore::open(folder) {
            Ok(file) => break file,
            Err(error) if started.elapsed() > PATIENCE => return Err(unsure(error)),
            Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
        }
    };
    let rows = file.scan("").await?;
    if !rows.is_empty() {
        store.take_over(&rows).await?;
        touch(folder)?;
    }
    file.retire().map_err(unsure)
}

/// Note a change for the gateway.
fn touch(folder: &Path) -> Result<(), RowError> {
    let mut made = fs::DirBuilder::new();
    made.recursive(true).mode(0o700);
    made.create(folder).map_err(unsure)?;
    let mut file = File::options();
    let file = file.create(true).append(true).mode(0o600);
    let mut file = file.open(folder.join("changes")).map_err(unsure)?;
    file.write_all(b".").map_err(unsure)
}

impl Store for Book {
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<Row>, RowError>> {
        Box::pin(async move {
            match self.place().await? {
                Place::Postgres(store) => store.get(key).await,
                Place::Files(file) => file.get(key).await,
            }
        })
    }

    fn scan<'a>(&'a self, prefix: &'a str) -> BoxFuture<'a, Result<Vec<(String, Row)>, RowError>> {
        Box::pin(async move {
            match self.place().await? {
                Place::Postgres(store) => store.scan(prefix).await,
                Place::Files(file) => file.scan(prefix).await,
            }
        })
    }

    fn commit(&self, changes: Vec<Change>) -> BoxFuture<'_, Result<(), RowError>> {
        Box::pin(async move {
            let store = match self.place().await? {
                Place::Postgres(store) => store,
                Place::Files(file) => return file.commit(changes).await,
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

    #[tokio::test(flavor = "multi_thread")]
    async fn a_write_that_waits_while_the_folder_moves_does_not_reach_the_old_file() {
        let dir = tempfile::tempdir().unwrap();
        let book = Arc::new(Book::at(dir.path(), "reports-a"));
        let change = |key: &str| Change {
            key: key.into(),
            expect: 0,
            body: Some("1".into()),
        };
        book.commit(vec![change("a")]).await.unwrap();
        let moving = FileStore::open(&book.folder()).unwrap();
        let late = tokio::spawn({
            let (book, change) = (book.clone(), change("b"));
            async move { book.commit(vec![change]).await }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        let binding = psys_ledger_pg::Journal {
            id: "id".into(),
            token: "token".into(),
        };
        seat::publish(dir.path(), &binding).unwrap();
        moving.retire().unwrap();
        // There is no such database, and the write says so instead of getting lost.
        assert!(late.await.unwrap().is_err());
        assert!(!book.folder().join("log.jsonl").exists());
    }
}
