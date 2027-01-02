// SPDX-License-Identifier: AGPL-3.0-only
//! The ledger in one local file, for a hub without a database server.
//!
//! Several processes may open the same file. A command such as an invitation
//! goes to the file directly, and the serving hub finds it there.
use crate::ledger::{Applied, BoxFuture, Change, Contents, Error, Kind, Ledger, Rows, apply};
use rusqlite::{Connection, OptionalExtension, params};
use std::{
    fs::File,
    io,
    os::unix::fs::OpenOptionsExt,
    path::Path,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

const TABLES: &str = "
    CREATE TABLE IF NOT EXISTS records (
        seq INTEGER PRIMARY KEY AUTOINCREMENT,
        kind TEXT NOT NULL, id TEXT NOT NULL,
        open INTEGER NOT NULL, body TEXT NOT NULL,
        UNIQUE (kind, id)
    );
    CREATE INDEX IF NOT EXISTS open_records ON records (kind, seq) WHERE open;
    CREATE TABLE IF NOT EXISTS receipts (
        seq INTEGER PRIMARY KEY AUTOINCREMENT,
        id TEXT NOT NULL UNIQUE, body TEXT NOT NULL
    );";

pub(crate) fn failed(error: rusqlite::Error) -> Error {
    Error::Store(error.to_string())
}

/// Open a file that only this user can read, with every commit on disk before
/// it counts.
pub(crate) fn open(path: &Path, tables: &str) -> Result<Connection, Error> {
    let created = File::options()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path);
    created.map_err(|error: io::Error| Error::Store(error.to_string()))?;
    let db = Connection::open(path).map_err(failed)?;
    db.busy_timeout(Duration::from_secs(10)).map_err(failed)?;
    db.pragma_update(None, "journal_mode", "WAL")
        .map_err(failed)?;
    db.pragma_update(None, "synchronous", "FULL")
        .map_err(failed)?;
    db.execute_batch(tables).map_err(failed)?;
    Ok(db)
}

#[derive(Clone)]
pub struct SqliteLedger {
    db: Arc<Mutex<Connection>>,
}

impl SqliteLedger {
    /// # Errors
    /// Fails if the file cannot be opened or written.
    pub fn open(path: &Path) -> Result<Self, Error> {
        Ok(Self {
            db: Arc::new(Mutex::new(open(path, TABLES)?)),
        })
    }

    /// Everything in the file. Keep other writers away until the copy is in use.
    ///
    /// # Errors
    /// Fails if the file cannot be read.
    pub fn contents(&self) -> Result<Contents, Error> {
        let db = self.db.lock().unwrap_or_else(PoisonError::into_inner);
        let mut contents = Contents::default();
        let sql = "SELECT id, open, body FROM records WHERE kind=?1 ORDER BY seq";
        let mut query = db.prepare(sql).map_err(failed)?;
        for kind in Kind::ALL {
            let row = |row: &rusqlite::Row<'_>| Ok((kind, row.get(0)?, row.get(1)?, row.get(2)?));
            let rows = query.query_map([kind.name()], row).map_err(failed)?;
            for row in rows {
                contents.records.push(row.map_err(failed)?);
            }
        }
        let sql = "SELECT id, body FROM receipts ORDER BY seq";
        let mut query = db.prepare(sql).map_err(failed)?;
        let rows = query.query_map([], |row| Ok((row.get(0)?, row.get(1)?)));
        let rows: Result<_, _> = rows.map_err(failed)?.collect();
        contents.receipts = rows.map_err(failed)?;
        Ok(contents)
    }
}

struct SqliteRows<'a>(&'a mut Connection);

impl Drop for SqliteRows<'_> {
    fn drop(&mut self) {
        if !self.0.is_autocommit() {
            // A failure here leaves the transaction to the next BEGIN, which
            // reports it.
            let _ = self.0.execute_batch("ROLLBACK");
        }
    }
}

impl Ledger for SqliteLedger {
    fn commit(&self, change: Change) -> BoxFuture<'_, Result<Applied, Error>> {
        let db = self.db.clone();
        Box::pin(async move {
            let runtime = tokio::runtime::Handle::current();
            // The file may be slow or locked. The work also runs to its end if
            // the caller goes away, so a transaction is never left half done.
            tokio::task::spawn_blocking(move || {
                let mut db = db.lock().unwrap_or_else(PoisonError::into_inner);
                db.execute_batch("BEGIN IMMEDIATE").map_err(failed)?;
                let mut rows = SqliteRows(&mut db);
                let applied = runtime.block_on(apply(&mut rows, &change))?;
                rows.0.execute_batch("COMMIT").map_err(failed)?;
                Ok(applied)
            })
            .await
            .map_err(|_| Error::Store("the ledger stopped".into()))?
        })
    }
}

fn ready<'a, T: Send + 'a>(result: Result<T, rusqlite::Error>) -> BoxFuture<'a, Result<T, Error>> {
    Box::pin(std::future::ready(result.map_err(failed)))
}

impl SqliteRows<'_> {
    fn texts(
        &self,
        sql: &str,
        params: impl rusqlite::Params,
    ) -> Result<Vec<String>, rusqlite::Error> {
        let mut query = self.0.prepare_cached(sql)?;
        query.query_map(params, |row| row.get(0))?.collect()
    }
}

impl Rows for SqliteRows<'_> {
    fn get<'a>(
        &'a mut self,
        kind: Kind,
        id: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, Error>> {
        ready(
            self.0
                .query_row(
                    "SELECT body FROM records WHERE kind=?1 AND id=?2",
                    params![kind.name(), id],
                    |row| row.get(0),
                )
                .optional(),
        )
    }

    fn list(&mut self, kind: Kind, open: bool) -> BoxFuture<'_, Result<Vec<String>, Error>> {
        let sql = if open {
            "SELECT body FROM records WHERE kind=?1 AND open ORDER BY seq"
        } else {
            "SELECT body FROM records WHERE kind=?1 ORDER BY seq"
        };
        ready(self.texts(sql, params![kind.name()]))
    }

    fn put<'a>(
        &'a mut self,
        kind: Kind,
        id: &'a str,
        open: bool,
        body: &'a str,
    ) -> BoxFuture<'a, Result<(), Error>> {
        ready(
            self.0
                .execute(
                    "INSERT INTO records (kind,id,open,body) VALUES (?1,?2,?3,?4)
                     ON CONFLICT (kind,id) DO UPDATE SET open=excluded.open, body=excluded.body",
                    params![kind.name(), id, open, body],
                )
                .map(drop),
        )
    }

    fn remove<'a>(&'a mut self, kind: Kind, id: &'a str) -> BoxFuture<'a, Result<(), Error>> {
        let sql = "DELETE FROM records WHERE kind=?1 AND id=?2";
        ready(self.0.execute(sql, params![kind.name(), id]).map(drop))
    }

    fn note<'a>(&'a mut self, id: &'a str, body: &'a str) -> BoxFuture<'a, Result<(), Error>> {
        let sql = "INSERT INTO receipts (id,body) VALUES (?1,?2)";
        ready(self.0.execute(sql, params![id, body]).map(drop))
    }

    fn notes(&mut self, limit: u32) -> BoxFuture<'_, Result<Vec<String>, Error>> {
        ready(self.texts(
            "SELECT body FROM receipts ORDER BY seq LIMIT ?1",
            params![limit],
        ))
    }

    fn settle<'a>(&'a mut self, id: &'a str) -> BoxFuture<'a, Result<(), Error>> {
        let sql = "DELETE FROM receipts WHERE id=?1";
        ready(self.0.execute(sql, params![id]).map(drop))
    }
}
