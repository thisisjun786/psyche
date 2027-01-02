// SPDX-License-Identifier: AGPL-3.0-only
//! The only place that accepts claims. The lock covers model calls too, so
//! withdrawal cannot race the last evidence check or a second ingest.
use anyhow::{Context, Result, ensure};
use chrono::DateTime;
use psys_cognition::mind::{
    claim::{Claim, Moment, Ref, Verdict},
    ports::{Mark, Said},
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    fs::File,
    io::BufRead,
    path::Path,
};

pub enum Record {
    Claim(Box<Claim>),
    Verdict(Verdict),
}

#[derive(Deserialize)]
struct Input {
    session: String,
    id: String,
    speaker: Option<String>,
    #[serde(default)]
    person: bool,
    at: String,
    text: String,
}

pub struct Ledger {
    pub db: Connection,
    _lease: File,
}

pub fn reference(id: String) -> Ref {
    Ref { id, revision: 1 }
}

pub(crate) fn number(row: &rusqlite::Row<'_>, column: usize) -> rusqlite::Result<u64> {
    let value = row.get::<_, i64>(column)?;
    value
        .try_into()
        .map_err(|_| rusqlite::Error::IntegralValueOutOfRange(column, value))
}

impl Ledger {
    // The display label is separate from the permanent random owner ID (1)
    // and the embedding model (2). Neither changes when a label is supplied.
    pub fn person_label(&self) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row("SELECT name FROM identity WHERE k=3", [], |r| r.get(0))
            .optional()?)
    }

    pub fn owner(&self) -> Result<psys_outlets::Owner> {
        let name: String = self
            .db
            .query_row("SELECT name FROM identity WHERE k=1", [], |r| r.get(0))?;
        psys_outlets::Owner::new("mind", &name, "cli").context("invalid ledger identity")
    }

    pub fn open(home: &Path, space: &str) -> Result<Self> {
        ensure!(!space.trim().is_empty(), "empty space");
        let dir = home.join(format!("{:x}", Sha256::digest(space)));
        std::fs::create_dir_all(&dir)?;
        let lease = File::options()
            .create(true)
            .append(true)
            .open(dir.join("lock"))?;
        lease.lock()?;
        let db = Connection::open(dir.join("ledger.sqlite"))?;
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=FULL;
             CREATE TABLE IF NOT EXISTS entries(seq INTEGER PRIMARY KEY, body TEXT);
             CREATE TABLE IF NOT EXISTS sources(
                 id TEXT PRIMARY KEY, session TEXT, place INTEGER, speaker TEXT,
                 at INTEGER, text TEXT, added INTEGER, done INTEGER, utc_offset_min INTEGER);
             CREATE INDEX IF NOT EXISTS positions ON sources(session,place);
             CREATE TABLE IF NOT EXISTS person_lines(id TEXT PRIMARY KEY);
             CREATE TABLE IF NOT EXISTS fallen(n INTEGER PRIMARY KEY, id TEXT UNIQUE);
             CREATE TABLE IF NOT EXISTS coverage(step INTEGER PRIMARY KEY, report TEXT);
             CREATE TABLE IF NOT EXISTS worker_done(k TEXT PRIMARY KEY, end INTEGER UNIQUE, count INTEGER);
             CREATE TABLE IF NOT EXISTS worker_records(
                 seq INTEGER PRIMARY KEY, end INTEGER, kind TEXT, at INTEGER, parents TEXT, extra TEXT);
             CREATE TABLE IF NOT EXISTS worker_state(generation INTEGER, stopped INTEGER, fence INTEGER);
             INSERT INTO worker_state SELECT 1,0,0 WHERE NOT EXISTS (SELECT 1 FROM worker_state);
             CREATE TABLE IF NOT EXISTS worker_tries(k TEXT PRIMARY KEY, attempts INTEGER, fence INTEGER, until_ms INTEGER);
             UPDATE worker_tries SET until_ms=0;
             CREATE TABLE IF NOT EXISTS verdicts(seq INTEGER PRIMARY KEY, body TEXT);
             CREATE TABLE IF NOT EXISTS vectors(
                 model TEXT, id TEXT, data BLOB, PRIMARY KEY(model,id));
             CREATE TABLE IF NOT EXISTS identity(k INTEGER PRIMARY KEY, name TEXT);
             INSERT OR IGNORE INTO identity VALUES(1,lower(hex(randomblob(16))));",
        )?;
        // Earlier ledgers kept only UTC instants. Leave their offsets unknown.
        if !db.column_exists(None, "sources", "utc_offset_min")? {
            db.execute("ALTER TABLE sources ADD COLUMN utc_offset_min INTEGER", [])?;
        }
        Ok(Self { db, _lease: lease })
    }

    /// Persist input before inference. Null `done` is the durable work queue.
    pub fn stage(&mut self, input: impl BufRead) -> Result<usize> {
        let mut label = self.person_label()?;
        let tx = self.db.transaction()?;
        ensure!(
            !tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM coverage c WHERE NOT EXISTS
             (SELECT 1 FROM worker_done d WHERE d.end=c.step))",
                [],
                |r| r.get::<_, bool>(0)
            )?,
            "pre-engine ledger: ingest original input into a new space"
        );
        let mut inserted = 0;
        for (index, row) in input.lines().enumerate() {
            let n = index + 1;
            let v: Input =
                serde_json::from_str(&row?).with_context(|| format!("invalid line {n}"))?;
            ensure!(
                !v.person || v.speaker.as_ref().is_some_and(|s| !s.trim().is_empty()),
                "person requires a nonempty speaker at line {n}"
            );
            ensure!(
                !v.id.trim().is_empty()
                    && !v.id.starts_with("record:")
                    && !v.id.starts_with("stretch:")
                    && !v.session.trim().is_empty()
                    && v.speaker.as_ref().is_none_or(|s| !s.trim().is_empty()),
                "invalid source identity at line {n}"
            );
            let time = DateTime::parse_from_rfc3339(&v.at)
                .with_context(|| format!("invalid time at line {n}"))?;
            let at = time.timestamp_millis();
            let offset = time.offset().local_minus_utc() / 60;
            let matches = tx
                .query_row(
                    "SELECT session=?2 AND speaker IS ?3 AND at=?4 AND text=?5
                        AND (utc_offset_min IS NULL OR utc_offset_min=?7),
                        EXISTS(SELECT 1 FROM person_lines WHERE id=?1) FROM sources WHERE id=?1
                     UNION ALL SELECT 1,?6 FROM fallen WHERE id=?1",
                    params![v.id, v.session, v.speaker, at, v.text, v.person, offset],
                    |r| Ok((r.get::<_, bool>(0)?, r.get::<_, bool>(1)?)),
                )
                .optional()?;
            if let Some((same, person)) = matches {
                ensure!(person == v.person, "conflicting person marker at line {n}");
                ensure!(same, "conflicting source id at line {n}");
                continue;
            }
            if v.person {
                if let Some(name) = &label {
                    ensure!(
                        v.speaker.as_ref() == Some(name),
                        "conflicting owner speaker at line {n}"
                    );
                } else {
                    tx.execute("INSERT INTO identity VALUES(3,?1)", [&v.speaker])?;
                    label.clone_from(&v.speaker);
                }
                tx.execute("INSERT INTO person_lines VALUES(?1)", [&v.id])?;
            }
            if inserted == 0 {
                tx.execute("INSERT INTO entries DEFAULT VALUES", [])?;
            }
            tx.execute(
                "INSERT INTO sources(id,session,place,speaker,at,text,added,utc_offset_min)
                 SELECT ?1,?2,coalesce(max(place),0)+1,?3,?4,?5,(SELECT max(seq) FROM entries),?6
                 FROM sources WHERE session=?2",
                params![v.id, v.session, v.speaker, at, v.text, offset],
            )?;
            inserted += 1;
        }
        tx.commit()?;
        Ok(inserted)
    }

    pub fn lines(&self) -> Result<Vec<(Said, bool)>> {
        self.lines_after(0)
    }

    pub fn lines_after(&self, after: u64) -> Result<Vec<(Said, bool)>> {
        let mut query = self.db.prepare(
            "SELECT id,session,place,coalesce(speaker,''),at,text,done IS NOT NULL,
                    id IN person_lines,utc_offset_min FROM sources WHERE added>?1 ORDER BY rowid",
        )?;
        let rows = query.query_map([i64::try_from(after)?], |r| {
            Ok((
                Said {
                    of: None,
                    source: reference(r.get(0)?),
                    session: r.get(1)?,
                    place: number(r, 2)?,
                    speaker: r.get(3)?,
                    person: r.get(7)?,
                    other: false,
                    at: Moment(r.get(4)?),
                    utc_offset_min: r.get(8)?,
                    text: r.get(5)?,
                },
                r.get(6)?,
            ))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn claims(&self) -> Result<Vec<(u64, Claim)>> {
        let mut q = self
            .db
            .prepare("SELECT seq,body FROM entries WHERE body IS NOT NULL ORDER BY seq")?;
        q.query_map([], |r| Ok((number(r, 0)?, r.get::<_, String>(1)?)))?
            .map(|row| {
                let (seq, body) = row?;
                Ok((seq, serde_json::from_str(&body)?))
            })
            .collect()
    }

    pub fn verdicts(&self) -> Result<Vec<(u64, Verdict)>> {
        let mut q = self
            .db
            .prepare("SELECT seq,body FROM verdicts ORDER BY seq")?;
        q.query_map([], |r| Ok((number(r, 0)?, r.get::<_, String>(1)?)))?
            .map(|row| {
                let (seq, body) = row?;
                Ok((seq, serde_json::from_str(&body)?))
            })
            .collect()
    }

    pub fn records(&self) -> Result<BTreeMap<u64, Record>> {
        Ok(self
            .claims()?
            .into_iter()
            .map(|(n, c)| (n, Record::Claim(Box::new(c))))
            .chain(
                self.verdicts()?
                    .into_iter()
                    .map(|(n, v)| (n, Record::Verdict(v))),
            )
            .collect())
    }
}

pub(crate) fn write(
    tx: &rusqlite::Transaction<'_>,
    claims: &[Claim],
    verdicts: &[Verdict],
) -> Result<i64> {
    if claims.is_empty() && verdicts.is_empty() {
        tx.execute("INSERT INTO entries DEFAULT VALUES", [])?;
    }
    let load = |parent: &Ref| -> Result<Record> {
        let seq = parent
            .id
            .strip_prefix("record:")
            .context("invalid parent")?
            .parse::<u64>()?;
        ensure!(
            parent.revision == 1 && parent.id == format!("record:{seq}"),
            "invalid revision"
        );
        let (body, verdict): (Option<String>, Option<String>) = tx.query_row(
            "SELECT e.body,v.body FROM entries e LEFT JOIN verdicts v USING(seq) WHERE seq=?1",
            [i64::try_from(seq)?],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if let Some(body) = body {
            Ok(Record::Claim(serde_json::from_str(&body)?))
        } else {
            Ok(Record::Verdict(serde_json::from_str(
                &verdict.context("withdrawn parent")?,
            )?))
        }
    };
    let fiction = |r: &Ref| -> Result<bool> {
        let Record::Claim(c) = load(r)? else {
            anyhow::bail!("verdict requires claims")
        };
        Ok(c.fiction)
    };
    for claim in claims {
        ensure!(!claim.rests_on().is_empty(), "claim without support");
        let mut kept = claim.clone();
        for q in &claim.evidence {
            let text: String =
                tx.query_row("SELECT text FROM sources WHERE id=?1", [&q.line.id], |r| {
                    r.get(0)
                })?;
            ensure!(
                q.line.revision == 1
                    && q.start < q.end
                    && text
                        .get(usize::try_from(q.start)?..usize::try_from(q.end)?)
                        .is_some(),
                "invalid evidence range"
            );
        }
        for parent in &claim.derived_from {
            kept.fiction |= match load(parent)? {
                Record::Claim(c) => c.fiction,
                Record::Verdict(v) => fiction(&v.earlier)?,
            };
        }
        tx.execute(
            "INSERT INTO entries(body) VALUES(?1)",
            [serde_json::to_string(&kept)?],
        )?;
    }
    for verdict in verdicts {
        ensure!(
            fiction(&verdict.earlier)? == fiction(&verdict.later)?,
            "cross-world verdict"
        );
        tx.execute("INSERT INTO entries DEFAULT VALUES", [])?;
        tx.execute(
            "INSERT INTO verdicts VALUES(?1,?2)",
            params![tx.last_insert_rowid(), serde_json::to_string(verdict)?],
        )?;
    }
    Ok(tx.last_insert_rowid())
}

impl Ledger {
    pub fn forget(&mut self, id: &str) -> Result<usize> {
        ensure!(
            !id.starts_with("record:") && !id.starts_with("stretch:") && !id.trim().is_empty(),
            "invalid source id"
        );
        let records = self.records()?;
        let tx = self.db.transaction()?;
        if tx.execute("DELETE FROM sources WHERE id=?1", [id])? == 0 {
            return Ok(0);
        }
        tx.execute("DELETE FROM person_lines WHERE id=?1", [id])?;
        let mut gone = HashSet::from([reference(id.to_owned())]);
        // Parents must already stand at commit time, so one forward pass suffices.
        for (seq, record) in records {
            let seq = i64::try_from(seq)?;
            let mut claim = match record {
                Record::Claim(c) => c,
                Record::Verdict(v) => {
                    if gone.contains(&v.earlier) || gone.contains(&v.later) {
                        gone.insert(reference(format!("record:{seq}")));
                        tx.execute("DELETE FROM verdicts WHERE seq=?1", [seq])?;
                    }
                    continue;
                }
            };
            let before = claim.evidence.len();
            claim.evidence.retain(|q| !gone.contains(&q.line));
            if (before != 0 && claim.evidence.is_empty())
                || claim.derived_from.iter().any(|p| gone.contains(p))
            {
                gone.insert(reference(format!("record:{seq}")));
                tx.execute("UPDATE entries SET body=NULL WHERE seq=?1", [seq])?;
            } else if before != claim.evidence.len() {
                tx.execute(
                    "UPDATE entries SET body=?2 WHERE seq=?1",
                    params![seq, serde_json::to_string(&claim)?],
                )?;
            }
        }
        let extras = tx
            .prepare("SELECT seq,parents FROM worker_records WHERE extra IS NOT NULL ORDER BY seq")?
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (seq, parents) in extras {
            if serde_json::from_str::<Vec<Ref>>(&parents)?
                .iter()
                .any(|r| gone.contains(r))
            {
                gone.insert(reference(format!("record:{seq}")));
                tx.execute("UPDATE worker_records SET extra=NULL WHERE seq=?1", [seq])?;
            }
        }
        let mut count = 0;
        for source in gone {
            count += tx.execute("INSERT OR IGNORE INTO fallen(id) VALUES(?1)", [&source.id])?;
            tx.execute("DELETE FROM vectors WHERE id=?1", [source.id])?;
        }
        tx.commit()?;
        Ok(count)
    }

    pub fn mark(&self) -> Result<Mark> {
        Ok(self.db.query_row(
            "SELECT coalesce(max(seq),0),(SELECT count(*) FROM fallen) FROM entries",
            [],
            |r| {
                Ok(Mark {
                    record: number(r, 0)?,
                    withdrawal: number(r, 1)?,
                })
            },
        )?)
    }

    pub fn stats(&self) -> Result<Value> {
        let mark = self.mark()?;
        Ok(self.db.query_row(
            "SELECT count(*),count(*)-count(done),(SELECT count(body) FROM entries),
             (SELECT count(*) FROM coverage) FROM sources",
            [],
            |r| {
                Ok(json!({
                    "sources":number(r,0)?, "pending":number(r,1)?,
                    "claims":number(r,2)?, "steps":number(r,3)?,
                    "record":mark.record,"withdrawals":mark.withdrawal
                }))
            },
        )?)
    }
}
