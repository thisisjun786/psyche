// SPDX-License-Identifier: MIT
//! Durable Moirai memories live in the migrated commit seat database, not
//! in PgView's disposable index. Only the trusted host opens this adapter.
use super::{Moment, Owner, Pool, Ref, Unsure, key};
use deadpool_postgres::Transaction;
use psyche_cognition::mind::{
    hygiene::{Memory, Signal, Stored},
    recall::{RankAudit, Selection, Withdrawals},
};
use psyche_outlets::outlets::SourceRef;
use serde_json::json;

type Result<T> = std::result::Result<T, Unsure>;

fn unavailable<T>(_: T) -> Unsure {
    Unsure("memory storage unavailable".into())
}

fn mismatch() -> Unsure {
    Unsure("memory could not be verified".into())
}

/// Names the item, so that the host can fix or remove it.
fn refused(m: &Memory) -> Unsure {
    Unsure(format!("memory {:?} cannot be stored", m.source.id))
}

/// Bind the authenticated scope once. The host supplies the live withdrawal
/// authority even when reading a restored snapshot of the seat database.
pub struct MemoryBook<'a> {
    pool: &'a Pool,
    live: &'a dyn Withdrawals,
    seat: i64,
    owner: String,
    project: &'a str,
    private: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Entry {
    pub stored: Stored,
    pub working: bool,
}

pub struct Search {
    pub selected: Vec<Memory>,
    pub audit: Vec<(Ref, RankAudit)>,
}

impl<'a> MemoryBook<'a> {
    pub fn new(
        pool: &'a Pool,
        live: &'a dyn Withdrawals,
        seat: i64,
        owner: &Owner,
        project: &'a str,
        private: bool,
    ) -> Self {
        Self {
            pool,
            live,
            seat,
            owner: key(owner),
            project,
            private,
        }
    }

    async fn begin<'b>(
        &self,
        db: &'b mut deadpool_postgres::Client,
        write: bool,
    ) -> Result<Transaction<'b>> {
        let tx = db.transaction().await.map_err(unavailable)?;
        tx.query_one("SELECT set_config('psyche_memory.seat',$1,true),
            set_config('psyche_memory.owner',$2,true), set_config('psyche_memory.project',$3,true),
            set_config('psyche_memory.private',$4,true), set_config('synchronous_commit','on',true)",
            &[&self.seat.to_string(),&self.owner,&self.project,&if self.private {"yes"} else {"no"}])
            .await.map_err(unavailable)?;
        if write {
            // Same lock order as seat withdrawal. No other writer can move a
            // source or advance its revision between verification and commit.
            tx.query_one(
                "SELECT id FROM psyche_seat.seats WHERE id=$1 FOR UPDATE",
                &[&self.seat],
            )
            .await
            .map_err(unavailable)?;
        }
        Ok(tx)
    }

    /// The same scoped read verifies a move and serves the result. Explicit
    /// predicates apply even on an installation owner connection.
    async fn rows(
        &self,
        tx: &Transaction<'_>,
        source: Option<&Ref>,
        working: bool,
        words: Option<&str>,
    ) -> Result<Vec<(Entry, f64)>> {
        // The parser takes quadratic time on some long runs of text without
        // spaces. Blank the punctuation it treats specially and split the rest.
        let split = |text| {
            format!(
                r##"regexp_replace(translate(left({text},65536),
                $$!"#$%&'()*+,-./:;<=>?@[\]^_`{{|}}~$$,repeat(' ',32)),'(\S{{255}})','\1 ','g')"##
            )
        };
        let (text, query) = (split("m.payload->'memory'->>'text'"), split("$8::text"));
        // OFFSET 0 parses each text once for both the filter and the rank.
        let sql = format!(
            "SELECT m.source,m.revision,m.private,m.working,m.payload,ts_rank(w.words,w.query)
             FROM psyche_seat.memories m JOIN psyche_seat.sources s
               ON (s.seat,s.id,s.revision)=(m.seat,m.source,m.revision)
             CROSS JOIN LATERAL (SELECT
               CASE WHEN $8::text IS NOT NULL THEN to_tsvector('simple',{text}) END AS words,
               plainto_tsquery('simple',{query}) AS query OFFSET 0) w
             WHERE m.seat=$1 AND m.owner=$2 AND m.project=$3 AND (NOT m.private OR $4)
               AND ($5::text IS NULL OR (m.source,m.revision)=($5,$6))
               AND (NOT $7 OR m.working) AND m.payload IS NOT NULL AND s.fallen IS NULL
               AND ($8::text IS NULL OR w.words @@ w.query)
             ORDER BY m.source,m.revision"
        );
        let rows = tx
            .query(
                &sql,
                &[
                    &self.seat,
                    &self.owner,
                    &self.project,
                    &self.private,
                    &source.map(|s| &s.id),
                    &source.map(|s| s.revision as i64),
                    &working,
                    &words,
                ],
            )
            .await
            .map_err(unavailable)?;
        rows.into_iter()
            .map(|r| {
                let stored: Stored = serde_json::from_value(r.get(4)).map_err(unavailable)?;
                let m = &stored.memory;
                if r.get::<_, &str>(0) != m.source.id
                    || r.get::<_, i64>(1) != m.source.revision as i64
                    || r.get::<_, bool>(2) != m.private
                {
                    return Err(mismatch());
                }
                Ok((
                    Entry {
                        stored,
                        working: r.get(3),
                    },
                    f64::from(r.get::<_, Option<f32>>(5).unwrap_or_default()),
                ))
            })
            .collect()
    }

    async fn one(&self, tx: &Transaction<'_>, source: &Ref) -> Result<Entry> {
        let mut rows = self.rows(tx, Some(source), false, None).await?;
        if rows.len() != 1 {
            return Err(mismatch());
        }
        Ok(rows.remove(0).0)
    }

    async fn visible(&self, now: Moment, words: Option<&str>) -> Result<Vec<(Entry, f64)>> {
        let mut db = self.pool.get().await.map_err(unavailable)?;
        let tx = self.begin(&mut db, false).await?;
        let mut rows = self.rows(&tx, None, false, words).await?;
        tx.commit().await.map_err(unavailable)?;
        drop(db);
        let refs: Vec<_> = rows
            .iter()
            .map(|(r, _)| SourceRef::from(&r.stored.memory.source))
            .collect();
        let fallen = self.live.fallen(&refs).await?;
        rows.retain(|(row, _)| {
            let m = &row.stored.memory;
            m.retention.permits(now) && !fallen.iter().any(|s| s.id == m.source.id)
        });
        Ok(rows)
    }

    /// Includes archived records. Filter by Stored::due for Pieria or
    /// Stored::doctor for non-fatal health warnings.
    pub async fn read(&self, now: Moment) -> Result<Vec<Entry>> {
        Ok(self
            .visible(now, None)
            .await?
            .into_iter()
            .map(|(r, _)| r)
            .collect())
    }

    /// Matches words in the first 65,536 characters of each text, since
    /// PostgreSQL rejects larger vectors. The selected text is complete.
    pub async fn search(&self, now: Moment, words: &str, limit: usize) -> Result<Search> {
        let mut hits: Vec<_> = self
            .visible(now, Some(words))
            .await?
            .into_iter()
            .map(|(e, score)| {
                let m = e.stored.memory;
                let reason = e.stored.usage.reason(now, m.created_at, score);
                (m, reason)
            })
            .collect();
        hits.sort_by(|(_, a), (_, b)| {
            b.relevance
                .total_cmp(&a.relevance)
                .then_with(|| b.effective_bucket.cmp(&a.effective_bucket))
                .then_with(|| b.recency.cmp(&a.recency))
        });
        let audit = hits
            .iter()
            .enumerate()
            .map(|(i, (m, reason))| {
                let selection = if i < limit {
                    Selection::Selected
                } else {
                    Selection::ExcludedByBudget
                };
                (
                    m.source.clone(),
                    RankAudit {
                        reason: *reason,
                        selection,
                    },
                )
            })
            .collect();
        let selected = hits.into_iter().take(limit).map(|(m, _)| m).collect();
        Ok(Search { selected, audit })
    }

    /// Call this before taking the seat lock. A withdrawal in this database
    /// after the check is still seen under the lock.
    async fn verify_live(&self, source: &Ref) -> Result<()> {
        if self.live.fallen(&[source.into()]).await?.is_empty() {
            Ok(())
        } else {
            Err(mismatch())
        }
    }

    /// False means that the source was withdrawn or replaced meanwhile, so
    /// this revision can never be stored.
    async fn persist(&self, tx: &Transaction<'_>, m: &Memory) -> Result<bool> {
        let source = tx
            .query_opt(
                "SELECT fallen IS NOT NULL,revision FROM psyche_seat.sources WHERE seat=$1 AND id=$2",
                &[&self.seat, &m.source.id],
            )
            .await
            .map_err(unavailable)?
            .ok_or_else(|| refused(m))?;
        match m.source.revision as i64 {
            _ if source.get(0) => return Ok(false),
            revision if revision < source.get(1) => return Ok(false),
            revision if revision > source.get(1) => return Err(refused(m)),
            _ => {}
        }
        let payload = json!(Stored::new(m.clone()));
        tx.execute("INSERT INTO psyche_seat.memories(seat,owner,project,source,revision,private,working,payload)
            SELECT $1,$2,$3,$4,$5,$6,true,$7 FROM psyche_seat.sources
            WHERE seat=$1 AND id=$4 AND revision=$5 AND fallen IS NULL
            ON CONFLICT DO NOTHING",
            &[&self.seat,&self.owner,&self.project,&m.source.id,&(m.source.revision as i64),&m.private,&payload])
            .await.map_err(unavailable)?;
        // A retry may encounter later usage, a settled decision or an
        // already-archived row. Never overwrite those with the initial state.
        if self.one(tx, &m.source).await?.stored.memory != *m {
            return Err(refused(m));
        }
        Ok(true)
    }

    async fn save(&self, tx: &Transaction<'_>, entry: &Entry) -> Result<()> {
        let m = &entry.stored.memory;
        let changed = tx.execute("UPDATE psyche_seat.memories SET working=$6,payload=$7
            WHERE seat=$1 AND owner=$2 AND project=$3 AND source=$4 AND revision=$5 AND payload IS NOT NULL",
            &[&self.seat,&self.owner,&self.project,&m.source.id,&(m.source.revision as i64),&entry.working,&json!(entry.stored)])
            .await.map_err(unavailable)?;
        if changed != 1 || self.one(tx, &m.source).await? != *entry {
            return Err(mismatch());
        }
        Ok(())
    }

    /// The next conversation write and idle sweep share one entry point.
    /// Keep the pending buffer until this returns success. The result names
    /// the items left out because their source was withdrawn or replaced.
    /// An item that conflicts with the seat, the scope or its stored copy, or
    /// whose text cannot be stored, fails with its ID and writes nothing.
    /// Retention that lapsed while idle hides a record from reads and cannot
    /// block the flush.
    pub async fn resume(&self, now: Moment, pending: &[Memory], next: &Memory) -> Result<Vec<Ref>> {
        let incoming = || pending.iter().chain([next]);
        for m in incoming() {
            if m.text.trim().is_empty() || m.text.contains('\0') || m.private && !self.private {
                return Err(refused(m));
            }
        }
        let is_due = |row: &Entry| {
            let m = &row.stored.memory;
            now >= m.prune_at || !m.retention.permits(now)
        };
        // Ask the live authority before taking the seat lock. It may need the
        // same lock or connection pool.
        let mut db = self.pool.get().await.map_err(unavailable)?;
        let tx = self.begin(&mut db, false).await?;
        let mut checked: Vec<SourceRef> = incoming().map(|m| (&m.source).into()).collect();
        for (row, _) in self.rows(&tx, None, true, None).await? {
            if is_due(&row) {
                checked.push((&row.stored.memory.source).into());
            }
        }
        tx.commit().await.map_err(unavailable)?;
        drop(db);
        let fallen = self.live.fallen(&checked).await?;
        checked.retain(|r| !fallen.iter().any(|f| f.id == r.id));

        let mut db = self.pool.get().await.map_err(unavailable)?;
        let tx = self.begin(&mut db, true).await?;
        let mut left_out = Vec::new();
        for m in pending {
            if !checked.contains(&(&m.source).into()) || !self.persist(&tx, m).await? {
                left_out.push(m.source.clone());
            }
        }
        for (mut row, _) in self.rows(&tx, None, true, None).await? {
            // A row that came due since the check waits for the next sweep.
            if is_due(&row) && checked.contains(&(&row.stored.memory.source).into()) {
                row.working = false;
                self.save(&tx, &row).await?;
            }
        }
        if !checked.contains(&(&next.source).into()) || !self.persist(&tx, next).await? {
            left_out.push(next.source.clone());
        }
        tx.commit().await.map_err(unavailable)?;
        Ok(left_out)
    }

    pub async fn demote(&self, now: Moment, expected: &Memory) -> Result<()> {
        self.verify_live(&expected.source).await?;
        let mut db = self.pool.get().await.map_err(unavailable)?;
        let tx = self.begin(&mut db, true).await?;
        let mut row = self.one(&tx, &expected.source).await?;
        if &row.stored.memory != expected || !expected.retention.permits(now) {
            return Err(mismatch());
        }
        if row.working {
            row.working = false;
            self.save(&tx, &row).await?;
        }
        tx.commit().await.map_err(unavailable)
    }

    /// Report an event confirmed by the host under its stable ID. After an
    /// uncertain result, retry with the same ID. A repeat returns false. A
    /// rendered question or unsuccessful delivery has no delivery event.
    pub async fn record(
        &self,
        now: Moment,
        source: &Ref,
        event: &str,
        signal: Signal,
    ) -> Result<bool> {
        if event.trim().is_empty() || event.contains('\0') {
            return Err(Unsure("an event needs a printable ID".into()));
        }
        self.verify_live(source).await?;
        let mut db = self.pool.get().await.map_err(unavailable)?;
        let tx = self.begin(&mut db, true).await?;
        let mut row = self.one(&tx, source).await?;
        let changed = row.stored.apply(event, signal, now);
        if changed {
            self.save(&tx, &row).await?;
        }
        tx.commit().await.map_err(unavailable)?;
        Ok(changed)
    }
}
