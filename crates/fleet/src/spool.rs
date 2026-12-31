// SPDX-License-Identifier: AGPL-3.0-only
//! What a worker must not lose: who it is, what it holds and what the hub has
//! not confirmed yet. Every change is on disk before the worker acts on it.
use crate::{
    key::Secret,
    ledger::{BODY, Error},
    records::{Body, Offer, Report},
    sqlite::{failed, open},
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    fs::{DirBuilder, File},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::Path,
    sync::{Mutex, MutexGuard, PoisonError},
};

const TABLES: &str = "
    CREATE TABLE IF NOT EXISTS identity (
        only_one INTEGER PRIMARY KEY CHECK (only_one = 1),
        hub TEXT NOT NULL, node TEXT NOT NULL,
        key TEXT NOT NULL, next TEXT
    );
    CREATE TABLE IF NOT EXISTS runs (
        job TEXT NOT NULL, epoch INTEGER NOT NULL,
        payload TEXT NOT NULL, trace TEXT NOT NULL DEFAULT 'null',
        reports INTEGER NOT NULL DEFAULT 0, ended INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (job, epoch)
    );
    CREATE TABLE IF NOT EXISTS outbox (
        seq INTEGER PRIMARY KEY AUTOINCREMENT,
        job TEXT NOT NULL, epoch INTEGER NOT NULL, n INTEGER NOT NULL,
        last INTEGER NOT NULL, body TEXT NOT NULL,
        UNIQUE (job, epoch, n)
    );";
/// One request carries at most this much, or one report.
const BATCH: usize = 2 << 20;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    pub hub: String,
    pub node: String,
    pub key: Secret,
    /// A new key that the hub may or may not know yet.
    pub next: Option<Secret>,
}

/// A run that this worker still answers for.
#[derive(Clone, Debug, PartialEq)]
pub struct Left {
    pub job: String,
    pub epoch: u64,
    pub payload: Value,
    /// What the runner wrote down to find its own processes again.
    pub trace: Value,
    /// It has ended, and the hub does not know yet.
    pub ended: bool,
}

pub struct Spool {
    db: Mutex<Connection>,
    /// Held for as long as the spool is open. Two workers with one identity
    /// would each start what the hub gave out once.
    _lock: File,
}

fn number(n: u64) -> Result<i64, Error> {
    i64::try_from(n).map_err(|_| Error::Store("a number is too large".into()))
}

fn text(value: &impl serde::Serialize) -> Result<String, Error> {
    serde_json::to_string(value).map_err(|e| Error::Store(e.to_string()))
}

fn parsed<T: serde::de::DeserializeOwned>(text: &str) -> Result<T, Error> {
    serde_json::from_str(text).map_err(|_| Error::Store("the spool cannot be read".into()))
}

impl Spool {
    /// Open the worker's private folder, or make it.
    ///
    /// # Errors
    /// Fails if another worker uses the folder or it cannot be written.
    pub fn open(folder: &Path) -> Result<Self, Error> {
        let io = |e: std::io::Error| Error::Store(format!("{}: {e}", folder.display()));
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(folder)
            .map_err(io)?;
        let lock = File::options()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(folder.join("lock"))
            .map_err(io)?;
        lock.try_lock()
            .map_err(|_| Error::Store("another worker is using this folder".into()))?;
        Ok(Self {
            db: Mutex::new(open(&folder.join("worker.db"), TABLES)?),
            _lock: lock,
        })
    }

    fn db(&self) -> MutexGuard<'_, Connection> {
        self.db.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// # Errors
    /// Fails if the spool cannot be read.
    pub fn identity(&self) -> Result<Option<Identity>, Error> {
        self.db()
            .query_row("SELECT hub,node,key,next FROM identity", [], |row| {
                Ok(Identity {
                    hub: row.get(0)?,
                    node: row.get(1)?,
                    key: Secret::from_text(&row.get::<_, String>(2)?),
                    next: row
                        .get::<_, Option<String>>(3)?
                        .map(|key| Secret::from_text(&key)),
                })
            })
            .optional()
            .map_err(failed)
    }

    /// Replace the identity. Runs and reports stay: the machine still has to
    /// end what it started, and a hub that did not hand it out ignores it.
    ///
    /// # Errors
    /// Fails if the spool cannot be written.
    pub fn identify(&self, who: &Identity) -> Result<(), Error> {
        self.db()
            .execute(
                "INSERT OR REPLACE INTO identity VALUES (1,?1,?2,?3,?4)",
                params![
                    who.hub,
                    who.node,
                    who.key.reveal(),
                    who.next.as_ref().map(Secret::reveal)
                ],
            )
            .map(drop)
            .map_err(failed)
    }

    /// Write down that this worker holds a run. False if it already did.
    ///
    /// # Errors
    /// Fails if the spool cannot be written. The run must not start then.
    pub fn take(&self, offer: &Offer) -> Result<bool, Error> {
        let new = self
            .db()
            .execute(
                "INSERT OR IGNORE INTO runs (job,epoch,payload) VALUES (?1,?2,?3)",
                params![offer.job, number(offer.epoch)?, text(&offer.payload)?],
            )
            .map_err(failed)?;
        Ok(new == 1)
    }

    /// # Errors
    /// Fails if the spool cannot be written.
    pub fn trace(&self, job: &str, epoch: u64, trace: &Value) -> Result<(), Error> {
        self.db()
            .execute(
                "UPDATE runs SET trace=?3 WHERE job=?1 AND epoch=?2",
                params![job, number(epoch)?, text(trace)?],
            )
            .map(drop)
            .map_err(failed)
    }

    /// Queue a report for the hub. False if the run had ended before, since the
    /// last report closes it.
    ///
    /// # Errors
    /// Fails if the report is too large or the spool cannot be written.
    pub fn push(&self, job: &str, epoch: u64, body: &Body) -> Result<bool, Error> {
        let mut line = text(body)?;
        if line.len() > BODY {
            let Body::Finished { ok, .. } = body else {
                return Err(Error::Store("the report is too large".into()));
            };
            // The work is over either way, so the hub has to hear of it.
            let result = json!({"error": "the result is too large", "succeeded": ok});
            line = text(&Body::Finished { ok: false, result })?;
        }
        let epoch = number(epoch)?;
        let mut db = self.db();
        let tx = db.transaction().map_err(failed)?;
        let n: Option<i64> = tx
            .query_row(
                "UPDATE runs SET reports=reports+1, ended=?3
                 WHERE job=?1 AND epoch=?2 AND NOT ended RETURNING reports",
                params![job, epoch, body.last()],
                |row| row.get(0),
            )
            .optional()
            .map_err(failed)?;
        let Some(n) = n else {
            return Ok(false);
        };
        tx.execute(
            "INSERT INTO outbox (job,epoch,n,last,body) VALUES (?1,?2,?3,?4,?5)",
            params![job, epoch, n, body.last(), line],
        )
        .map_err(failed)?;
        tx.commit().map_err(failed)?;
        Ok(true)
    }

    /// # Errors
    /// Fails if the spool cannot be read.
    pub fn held(&self) -> Result<Vec<Left>, Error> {
        let db = self.db();
        let mut query = db
            .prepare_cached("SELECT job,epoch,payload,trace,ended FROM runs ORDER BY rowid")
            .map_err(failed)?;
        let rows = query
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, bool>(4)?,
                ))
            })
            .map_err(failed)?;
        rows.map(|row| {
            let (job, epoch, payload, trace, ended) = row.map_err(failed)?;
            Ok(Left {
                job,
                epoch: epoch.unsigned_abs(),
                payload: parsed(&payload)?,
                trace: parsed(&trace)?,
                ended,
            })
        })
        .collect()
    }

    /// The oldest reports that the hub has not confirmed.
    ///
    /// # Errors
    /// Fails if the spool cannot be read.
    pub fn outbox(&self) -> Result<Vec<Report>, Error> {
        let db = self.db();
        let mut query = db
            .prepare_cached("SELECT job,epoch,n,body FROM outbox ORDER BY seq LIMIT 64")
            .map_err(failed)?;
        let mut rows = query.query([]).map_err(failed)?;
        let mut size = 0;
        let mut reports = Vec::new();
        while let Some(row) = rows.next().map_err(failed)? {
            let body: String = row.get(3).map_err(failed)?;
            size += body.len();
            if size > BATCH && !reports.is_empty() {
                break;
            }
            reports.push(Report {
                job: row.get(0).map_err(failed)?,
                epoch: row.get::<_, i64>(1).map_err(failed)?.unsigned_abs(),
                n: row.get::<_, i64>(2).map_err(failed)?.unsigned_abs(),
                body: parsed(&body)?,
            });
        }
        Ok(reports)
    }

    /// The hub answered for this report. With the last one the run is over.
    ///
    /// # Errors
    /// Fails if the spool cannot be written. The report is then sent again.
    pub fn confirmed(&self, report: &Report) -> Result<(), Error> {
        let (epoch, n) = (number(report.epoch)?, number(report.n)?);
        let mut db = self.db();
        let tx = db.transaction().map_err(failed)?;
        tx.execute(
            "DELETE FROM outbox WHERE job=?1 AND epoch=?2 AND n=?3",
            params![report.job, epoch, n],
        )
        .map_err(failed)?;
        if report.body.last() {
            tx.execute(
                "DELETE FROM runs WHERE job=?1 AND epoch=?2",
                params![report.job, epoch],
            )
            .map_err(failed)?;
        }
        tx.commit().map_err(failed)
    }
}
