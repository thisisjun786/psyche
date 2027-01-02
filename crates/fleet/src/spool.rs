// SPDX-License-Identifier: AGPL-3.0-only
//! What a worker must not lose: who it is, what it holds and what the hub has
//! not confirmed yet. Every change is on disk before the worker acts on it.
use crate::{
    key::{Digest, Secret},
    ledger::{BODY, Error},
    records::{Body, Exit, Offer, Report},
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
        key TEXT NOT NULL, next TEXT,
        pin TEXT, era INTEGER NOT NULL DEFAULT 1
    );
    CREATE TABLE IF NOT EXISTS joining (
        only_one INTEGER PRIMARY KEY CHECK (only_one = 1),
        hub TEXT NOT NULL, invite TEXT NOT NULL, key TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS runs (
        era INTEGER NOT NULL, job TEXT NOT NULL, epoch INTEGER NOT NULL,
        payload TEXT NOT NULL, trace TEXT NOT NULL DEFAULT 'null',
        reports INTEGER NOT NULL DEFAULT 0, ended INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (era, job, epoch)
    );
    CREATE TABLE IF NOT EXISTS outbox (
        seq INTEGER PRIMARY KEY AUTOINCREMENT,
        era INTEGER NOT NULL, job TEXT NOT NULL, epoch INTEGER NOT NULL, n INTEGER NOT NULL,
        last INTEGER NOT NULL, body TEXT NOT NULL,
        UNIQUE (era, job, epoch, n)
    );
    CREATE TABLE IF NOT EXISTS unconfirmed (
        era INTEGER NOT NULL, job TEXT NOT NULL, epoch INTEGER NOT NULL,
        why TEXT NOT NULL, checked INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (era, job, epoch)
    );";
/// The database in the worker's folder.
const FILE: &str = "worker.db";
/// The most of a reason that is kept, in bytes.
const WHY: usize = 1000;
/// Two hubs can give out the same job and epoch. Each time the machine joins, a
/// new era begins, and only what belongs to it is shown to the hub.
const NOW: &str = "era=(SELECT era FROM identity)";
/// One request carries at most this much, or one report.
const BATCH: usize = 2 << 20;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    pub hub: String,
    pub node: String,
    pub key: Secret,
    /// A new key that the hub may or may not know yet.
    pub next: Option<Secret>,
    /// The digest of the hub's certificate.
    pub pin: Option<Digest>,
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
    /// Why the runner could not tell whether it has ended.
    pub unconfirmed: Option<String>,
    /// A person looked afterwards and found that nothing of it is left.
    pub checked: bool,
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
            db: Mutex::new(open(&folder.join(FILE), TABLES)?),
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
            .query_row("SELECT hub,node,key,next,pin FROM identity", [], |row| {
                Ok(Identity {
                    hub: row.get(0)?,
                    node: row.get(1)?,
                    key: Secret::from_text(&row.get::<_, String>(2)?),
                    next: row
                        .get::<_, Option<String>>(3)?
                        .map(|key| Secret::from_text(&key)),
                    pin: row
                        .get::<_, Option<String>>(4)?
                        .and_then(|pin| Digest::parse(&pin)),
                })
            })
            .optional()
            .map_err(failed)
    }

    /// Update what this machine is to the hub it already belongs to.
    ///
    /// # Errors
    /// Fails if the spool cannot be written.
    pub fn identify(&self, who: &Identity) -> Result<(), Error> {
        self.write(who, 0)
    }

    /// Become a new member of a hub. Runs and reports of an earlier membership
    /// stay on disk, but no hub hears of them any more. The worker ends such
    /// runs when it starts.
    ///
    /// # Errors
    /// Fails if the spool cannot be written.
    pub fn enter(&self, who: &Identity) -> Result<(), Error> {
        self.write(who, 1)
    }

    fn write(&self, who: &Identity, step: i64) -> Result<(), Error> {
        let mut db = self.db();
        let tx = db.transaction().map_err(failed)?;
        tx.execute(
            "INSERT INTO identity (only_one,hub,node,key,next,pin)
             VALUES (1,?1,?2,?3,?4,?6)
             ON CONFLICT (only_one) DO UPDATE SET hub=excluded.hub, node=excluded.node,
             key=excluded.key, next=excluded.next, pin=excluded.pin, era=era+?5",
            params![
                who.hub,
                who.node,
                who.key.reveal(),
                who.next.as_ref().map(Secret::reveal),
                step,
                who.pin.as_ref().map(Digest::text)
            ],
        )
        .map_err(failed)?;
        if step > 0 {
            tx.execute("DELETE FROM joining", []).map_err(failed)?;
        }
        tx.commit().map_err(failed)
    }

    /// The key to join with. The same invitation gets the same key until it was
    /// answered. The present membership stays valid meanwhile.
    ///
    /// # Errors
    /// Fails if the spool cannot be written.
    pub fn joining(&self, hub: &str, invite: &str) -> Result<Secret, Error> {
        let fresh = Secret::fresh()?;
        let db = self.db();
        db.execute(
            "INSERT INTO joining VALUES (1,?1,?2,?3)
             ON CONFLICT (only_one) DO UPDATE SET hub=excluded.hub, invite=excluded.invite,
             key=excluded.key WHERE hub<>excluded.hub OR invite<>excluded.invite",
            params![hub, invite, fresh.reveal()],
        )
        .map_err(failed)?;
        db.query_row("SELECT key FROM joining", [], |row| row.get::<_, String>(0))
            .map(|key| Secret::from_text(&key))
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
                "INSERT OR IGNORE INTO runs (era,job,epoch,payload)
                 SELECT era,?1,?2,?3 FROM identity",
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
                &format!("UPDATE runs SET trace=?3 WHERE job=?1 AND epoch=?2 AND {NOW}"),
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
            // The work is over either way, so the hub has to hear of it.
            line = match body {
                Body::Finished { ok, .. } => {
                    let result = json!({"error": "the result is too large", "succeeded": ok});
                    text(&Body::Finished { ok: false, result })?
                }
                Body::Terminated { exit } => {
                    // JSON can use six bytes for one control byte. Leave room
                    // for the rest of the exit and cut only between characters.
                    let note = exit.note.as_deref().unwrap_or_default();
                    let prefix = &note[..note.floor_char_boundary(BODY / 8)];
                    let exit = Exit {
                        note: Some(format!("{prefix}…")),
                        ..*exit
                    };
                    text(&Body::Terminated { exit })?
                }
                _ => return Err(Error::Store("the report is too large".into())),
            };
        }
        let epoch = number(epoch)?;
        let mut db = self.db();
        let tx = db.transaction().map_err(failed)?;
        let n: Option<i64> = tx
            .query_row(
                &format!(
                    "UPDATE runs SET reports=reports+1, ended=?3
                     WHERE job=?1 AND epoch=?2 AND NOT ended AND {NOW} RETURNING reports"
                ),
                params![job, epoch, body.last()],
                |row| row.get(0),
            )
            .optional()
            .map_err(failed)?;
        let Some(n) = n else {
            return Ok(false);
        };
        tx.execute(
            "INSERT INTO outbox (era,job,epoch,n,last,body)
             SELECT era,?1,?2,?3,?4,?5 FROM identity",
            params![job, epoch, n, body.last(), line],
        )
        .map_err(failed)?;
        tx.commit().map_err(failed)?;
        Ok(true)
    }

    /// The runs that the present hub gave out.
    ///
    /// # Errors
    /// Fails if the spool cannot be read.
    pub fn held(&self) -> Result<Vec<Left>, Error> {
        self.runs(NOW)
    }

    /// Runs of earlier memberships that have not ended for certain.
    ///
    /// # Errors
    /// Fails if the spool cannot be read.
    pub fn strays(&self) -> Result<Vec<Left>, Error> {
        self.runs(&format!("NOT ended AND NOT {NOW}"))
    }

    /// The strays have ended.
    ///
    /// # Errors
    /// Fails if the spool cannot be written.
    pub fn cleared(&self) -> Result<(), Error> {
        self.db()
            .execute(&format!("UPDATE runs SET ended=1 WHERE NOT {NOW}"), [])
            .map(drop)
            .map_err(failed)
    }

    /// The runner cannot tell whether this run has ended, and a person has to
    /// look. Of two runs with the same job and epoch, `left` names the one of
    /// the present hub unless `stray` is set.
    ///
    /// # Errors
    /// Fails if the spool cannot be written.
    pub fn doubt(&self, left: &Left, stray: bool, why: &str) -> Result<(), Error> {
        let why = &why[..why.floor_char_boundary(WHY)];
        let not = if stray { "NOT" } else { "" };
        self.db()
            .execute(
                &format!(
                    "INSERT INTO unconfirmed (era,job,epoch,why)
                     SELECT era,job,epoch,?3 FROM runs
                     WHERE job=?1 AND epoch=?2 AND NOT ended AND {not} {NOW}
                     ON CONFLICT (era,job,epoch) DO UPDATE SET why=excluded.why
                     WHERE why<>excluded.why"
                ),
                params![left.job, number(left.epoch)?, why],
            )
            .map(drop)
            .map_err(failed)
    }

    /// A person looked and found that nothing of this run is left. It counts
    /// only for a run that the runner was in doubt about.
    ///
    /// # Errors
    /// Fails if the spool cannot be written.
    pub fn checked(&self, job: &str, epoch: u64) -> Result<(), Error> {
        self.db()
            .execute(
                &format!("UPDATE unconfirmed SET checked=1 WHERE job=?1 AND epoch=?2 AND {NOW}"),
                params![job, number(epoch)?],
            )
            .map(drop)
            .map_err(failed)
    }

    fn runs(&self, which: &str) -> Result<Vec<Left>, Error> {
        runs(&self.db(), which)
    }

    /// Whether the hub has confirmed every report about this act.
    ///
    /// # Errors
    /// Fails if the spool cannot be read.
    pub fn told(&self, job: &str, epoch: u64, act: &str) -> Result<bool, Error> {
        let sql = format!(
            "SELECT NOT EXISTS (SELECT 1 FROM outbox WHERE job=?1 AND epoch=?2
             AND {NOW} AND json_extract(body,'$.act.name')=?3)"
        );
        self.db()
            .query_row(&sql, params![job, number(epoch)?, act], |row| row.get(0))
            .map_err(failed)
    }

    /// The oldest reports that the hub has not confirmed.
    ///
    /// # Errors
    /// Fails if the spool cannot be read.
    pub fn outbox(&self) -> Result<Vec<Report>, Error> {
        let db = self.db();
        let mut query = db
            .prepare_cached(&format!(
                "SELECT job,epoch,n,body FROM outbox WHERE {NOW} ORDER BY seq LIMIT 64"
            ))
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
            &format!("DELETE FROM outbox WHERE job=?1 AND epoch=?2 AND n=?3 AND {NOW}"),
            params![report.job, epoch, n],
        )
        .map_err(failed)?;
        if report.body.last() {
            tx.execute(
                &format!("DELETE FROM runs WHERE job=?1 AND epoch=?2 AND {NOW}"),
                params![report.job, epoch],
            )
            .map_err(failed)?;
            tx.execute(
                &format!("DELETE FROM unconfirmed WHERE job=?1 AND epoch=?2 AND {NOW}"),
                params![report.job, epoch],
            )
            .map_err(failed)?;
        }
        tx.commit().map_err(failed)
    }
}

fn runs(db: &Connection, which: &str) -> Result<Vec<Left>, Error> {
    let sql = format!(
        "SELECT job,epoch,payload,trace,ended,why,coalesce(checked,0)
         FROM runs LEFT JOIN unconfirmed USING (era,job,epoch)
         WHERE {which} ORDER BY runs.rowid"
    );
    let mut query = db.prepare_cached(&sql).map_err(failed)?;
    let rows = query
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                (row.get(4)?, row.get(5)?, row.get(6)?),
            ))
        })
        .map_err(failed)?;
    rows.map(|row| {
        let (job, epoch, payload, trace, (ended, unconfirmed, checked)) = row.map_err(failed)?;
        Ok(Left {
            job,
            epoch: epoch.unsigned_abs(),
            payload: parsed(&payload)?,
            trace: parsed(&trace)?,
            ended,
            unconfirmed,
            checked,
        })
    })
    .collect()
}

/// The runs that wait for a person to look at this computer, also those of an
/// earlier hub. It works beside a worker that is using the folder.
///
/// # Errors
/// Fails if the spool cannot be read.
pub fn unconfirmed(folder: &Path) -> Result<Vec<Left>, Error> {
    let Some(db) = beside(folder)? else {
        return Ok(Vec::new());
    };
    runs(&db, "NOT ended AND why IS NOT NULL AND NOT checked")
}

/// A person looked at this computer and found that nothing of this job is left.
/// The worker then ends its runs and takes new work, at once or when it starts.
/// Returns how many runs waited for this.
///
/// # Errors
/// Fails if the spool cannot be written.
pub fn check(folder: &Path, job: &str) -> Result<usize, Error> {
    let Some(db) = beside(folder)? else {
        return Ok(0);
    };
    db.execute(
        "UPDATE unconfirmed SET checked=1 WHERE job=?1 AND NOT checked AND EXISTS (
         SELECT 1 FROM runs WHERE runs.era=unconfirmed.era AND runs.job=unconfirmed.job
         AND runs.epoch=unconfirmed.epoch AND NOT ended)",
        [job],
    )
    .map_err(failed)
}

/// Each write here is one statement, so it needs no lock on the folder. `None`
/// if no worker has used it.
fn beside(folder: &Path) -> Result<Option<Connection>, Error> {
    let file = folder.join(FILE);
    file.exists().then(|| open(&file, TABLES)).transpose()
}
