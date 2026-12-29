// SPDX-License-Identifier: AGPL-3.0-only
//! Durable Moirai memories live in the migrated commit seat database, not
//! in PgView's disposable index. Only the trusted host opens this adapter.
use super::{Moment, Owner, Pool, Ref, Unsure, key};
use deadpool_postgres::Transaction;
use psyche_cognition::mind::{
    hygiene::{LastRank, Memory, Signal, Stored},
    recall::{RankAudit, Selection, Usage, Withdrawals},
};
use psyche_outlets::outlets::SourceRef;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashSet};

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

fn keys(sources: &[Ref]) -> (Vec<&str>, Vec<i64>) {
    sources
        .iter()
        .map(|s| (s.id.as_str(), s.revision as i64))
        .unzip()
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

/// Rows moved in one transaction. The seat stays locked for that long.
const CHUNK: usize = 256;

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub stored: Stored,
    pub working: bool,
}

/// One host-confirmed event for one memory, under its stable ID.
#[derive(Clone, Debug)]
pub struct Report {
    pub source: Ref,
    pub event: String,
    pub signal: Signal,
    pub at: Moment,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Settled {
    /// Withdrawn or replaced before they were stored.
    pub left_out: Vec<Ref>,
    /// Events that were new.
    pub counted: usize,
    pub archived: usize,
    /// When the next memory is due, unless it is used before.
    pub next: Option<Moment>,
}

impl Settled {
    fn wait(&mut self, row: &Entry) {
        let at = row.stored.prunable_at();
        if at < Moment(i64::MAX) {
            self.next = Some(self.next.map_or(at, |next| next.min(at)));
        }
    }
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
        sources: Option<&[Ref]>,
        working: bool,
        words: Option<&str>,
    ) -> Result<Vec<(Entry, f64)>> {
        // Match the restore-time expression index. Keeping the predicate on
        // the original table lets PostgreSQL use GIN before ranking candidates.
        let split = |text: &str| psyche_storage::schema::MEMORY_TERMS.replace("@text@", text);
        let text = split("m.payload->'memory'->>'text'");
        let query = split("$8::text");
        let sql = format!(
            "SELECT m.source,m.revision,m.private,m.working,m.payload,
                    CASE WHEN $8::text IS NOT NULL THEN ts_rank(to_tsvector('simple',{text}),q.query) END
             FROM psyche_seat.memories m JOIN psyche_seat.sources s
               ON (s.seat,s.id,s.revision)=(m.seat,m.source,m.revision)
             CROSS JOIN (SELECT plainto_tsquery('simple',{query}) AS query OFFSET 0) q
             WHERE m.seat=$1 AND m.owner=$2 AND m.project=$3 AND (NOT m.private OR $4)
               AND ($5::text[] IS NULL OR (m.source,m.revision) IN
                    (SELECT * FROM unnest($5::text[],$6::bigint[])))
               AND (NOT $7 OR m.working) AND m.payload IS NOT NULL AND s.fallen IS NULL
               AND ($8::text IS NULL OR to_tsvector('simple',{text}) @@ q.query)
             ORDER BY m.source,m.revision"
        );
        let keys = sources.map(keys).unzip();
        let rows = tx
            .query(
                &sql,
                &[
                    &self.seat,
                    &self.owner,
                    &self.project,
                    &self.private,
                    &keys.0,
                    &keys.1,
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
        let mut rows = self
            .rows(tx, Some(std::slice::from_ref(source)), false, None)
            .await?;
        if rows.len() != 1 {
            return Err(mismatch());
        }
        Ok(rows.remove(0).0)
    }

    async fn visible(
        &self,
        now: Moment,
        sources: Option<&[Ref]>,
        words: Option<&str>,
    ) -> Result<Vec<(Entry, f64)>> {
        let mut db = self.pool.get().await.map_err(unavailable)?;
        let tx = self.begin(&mut db, false).await?;
        let mut rows = self.rows(&tx, sources, false, words).await?;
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
            .visible(now, None, None)
            .await?
            .into_iter()
            .map(|(r, _)| r)
            .collect())
    }

    /// Only these, for a host that knows what it is looking for.
    pub async fn find(&self, now: Moment, sources: &[Ref]) -> Result<Vec<Entry>> {
        let found = self.visible(now, Some(sources), None).await?;
        Ok(found.into_iter().map(|(r, _)| r).collect())
    }

    /// Counts without any text: whether each memory is in the working set and
    /// how it was used. A memory that is both working and unused is left out.
    pub async fn habits(&self) -> Result<Vec<(Ref, bool, Usage)>> {
        let mut db = self.pool.get().await.map_err(unavailable)?;
        let tx = self.begin(&mut db, false).await?;
        let rows = tx
            .query(
                "SELECT m.source,m.revision,m.working,m.payload->'usage'
                 FROM psyche_seat.memories m JOIN psyche_seat.sources s
                   ON (s.seat,s.id,s.revision)=(m.seat,m.source,m.revision)
                 WHERE m.seat=$1 AND m.owner=$2 AND m.project=$3 AND (NOT m.private OR $4)
                   AND m.payload IS NOT NULL AND s.fallen IS NULL
                   AND (NOT m.working OR m.payload->'usage'->>'last_used_at' IS NOT NULL)",
                &[&self.seat, &self.owner, &self.project, &self.private],
            )
            .await
            .map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        rows.iter()
            .map(|r| {
                let source = Ref {
                    id: r.get(0),
                    revision: r.get::<_, i64>(1) as u64,
                };
                let usage = serde_json::from_value(r.get(3)).map_err(unavailable)?;
                Ok((source, r.get(2), usage))
            })
            .collect()
    }

    /// IDs of the latest events that memories here remember. A host that
    /// starts again finds in them how far its reports came.
    pub async fn events(&self) -> Result<BTreeSet<String>> {
        let mut db = self.pool.get().await.map_err(unavailable)?;
        let tx = self.begin(&mut db, false).await?;
        let rows = tx
            .query(
                "SELECT DISTINCT e.id FROM psyche_seat.memories m,
                        jsonb_array_elements_text(
                            (m.payload->'exposures')||(m.payload->'events')) AS e(id)
                 WHERE m.seat=$1 AND m.owner=$2 AND m.project=$3 AND (NOT m.private OR $4)",
                &[&self.seat, &self.owner, &self.project, &self.private],
            )
            .await
            .map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        Ok(rows.iter().map(|r| r.get(0)).collect())
    }

    /// Matches words in the first 65,536 characters of each text, since
    /// PostgreSQL rejects larger vectors. The selected text is complete.
    pub async fn search(&self, now: Moment, words: &str, limit: usize) -> Result<Search> {
        let mut hits: Vec<_> = self
            .visible(now, None, Some(words))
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

    /// Every row is read back and compared before the caller may commit.
    async fn save(&self, tx: &Transaction<'_>, entries: &[Entry]) -> Result<()> {
        let sources: Vec<Ref> = entries
            .iter()
            .map(|e| e.stored.memory.source.clone())
            .collect();
        let (ids, revisions) = keys(&sources);
        let working: Vec<bool> = entries.iter().map(|e| e.working).collect();
        let payloads: Vec<Value> = entries.iter().map(|e| json!(e.stored)).collect();
        let changed = tx
            .execute(
                "UPDATE psyche_seat.memories m SET working=n.working,payload=n.payload
                 FROM unnest($4::text[],$5::bigint[],$6::bool[],$7::jsonb[])
                      AS n(source,revision,working,payload)
                 WHERE m.seat=$1 AND m.owner=$2 AND m.project=$3
                   AND (m.source,m.revision)=(n.source,n.revision) AND m.payload IS NOT NULL",
                &[
                    &self.seat,
                    &self.owner,
                    &self.project,
                    &ids,
                    &revisions,
                    &working,
                    &payloads,
                ],
            )
            .await
            .map_err(unavailable)?;
        let stored = self.rows(tx, Some(&sources), false, None).await?;
        let exact = entries.iter().all(|e| stored.iter().any(|(s, _)| s == e));
        if changed != entries.len() as u64 || stored.len() != entries.len() || !exact {
            return Err(mismatch());
        }
        Ok(())
    }

    fn check<'m>(&self, items: impl Iterator<Item = &'m Memory>) -> Result<()> {
        for m in items {
            if m.text.trim().is_empty() || m.text.contains('\0') || m.private && !self.private {
                return Err(refused(m));
            }
        }
        Ok(())
    }

    /// Those of `sources` that the live authority still lets stand. Ask it
    /// before taking the seat lock.
    async fn standing(&self, sources: &[Ref]) -> Result<HashSet<Ref>> {
        let refs: Vec<SourceRef> = sources.iter().map(Into::into).collect();
        let fallen = self.live.fallen(&refs).await?;
        let fallen: HashSet<_> = fallen.iter().map(|f| &f.id).collect();
        Ok(sources
            .iter()
            .filter(|s| !fallen.contains(&s.id))
            .cloned()
            .collect())
    }

    /// The number of the last seat record stored here, withdrawn ones
    /// included. A host continues its flush after it.
    pub async fn through(&self) -> Result<u64> {
        let mut db = self.pool.get().await.map_err(unavailable)?;
        let tx = self.begin(&mut db, false).await?;
        let last: Option<i64> = tx
            .query_one(
                "SELECT max(substring(source FROM '^record:([0-9]{1,18})$')::bigint)
                 FROM psyche_seat.memories WHERE seat=$1 AND owner=$2 AND project=$3",
                &[&self.seat, &self.owner, &self.project],
            )
            .await
            .map_err(unavailable)?
            .get(0);
        tx.commit().await.map_err(unavailable)?;
        Ok(last.unwrap_or(0) as u64)
    }

    /// Store everything pending, then the events reported since, and only then
    /// archive what is due. Use this after an absence, before the conversation
    /// goes on. Work moves in short transactions, in order, so an interruption
    /// leaves a stored prefix and the same call can finish later. Nothing is
    /// archived while an earlier part could not be stored. Each batch of events
    /// is stored before the next one, so give them oldest first. Conflicts fail
    /// as they do in [`Self::resume`].
    pub async fn settle(
        &self,
        now: Moment,
        pending: &[Memory],
        events: &[Vec<Report>],
        ranks: &[(Ref, LastRank)],
    ) -> Result<Settled> {
        self.check(pending.iter())?;
        let mut done = Settled::default();
        for chunk in pending.chunks(CHUNK) {
            done.left_out.extend(self.flush(chunk).await?);
        }
        for batch in events {
            done.counted += self.report(batch, &[]).await?;
        }
        self.report(&[], ranks).await?;
        let mut db = self.pool.get().await.map_err(unavailable)?;
        let tx = self.begin(&mut db, false).await?;
        let mut due = Vec::new();
        for (row, _) in self.rows(&tx, None, true, None).await? {
            if row.stored.prunable(now) {
                due.push(row.stored.memory.source);
            } else {
                done.wait(&row);
            }
        }
        tx.commit().await.map_err(unavailable)?;
        drop(db);
        for chunk in due.chunks(CHUNK) {
            let standing: Vec<Ref> = self.standing(chunk).await?.into_iter().collect();
            let mut db = self.pool.get().await.map_err(unavailable)?;
            let tx = self.begin(&mut db, true).await?;
            // Look again under the lock. A use may have been reported since.
            let mut rows = Vec::new();
            for (mut row, _) in self.rows(&tx, Some(&standing), true, None).await? {
                if row.stored.prunable(now) {
                    row.working = false;
                    rows.push(row);
                } else {
                    done.wait(&row);
                }
            }
            self.save(&tx, &rows).await?;
            tx.commit().await.map_err(unavailable)?;
            done.archived += rows.len();
        }
        Ok(done)
    }

    async fn flush(&self, items: &[Memory]) -> Result<Vec<Ref>> {
        let sources: Vec<Ref> = items.iter().map(|m| m.source.clone()).collect();
        let standing = self.standing(&sources).await?;
        let mut db = self.pool.get().await.map_err(unavailable)?;
        let tx = self.begin(&mut db, true).await?;
        let (ids, revisions) = keys(&sources);
        let current: BTreeMap<String, (bool, i64)> = tx
            .query(
                "SELECT id,fallen IS NOT NULL,revision FROM psyche_seat.sources
                 WHERE seat=$1 AND id=ANY($2)",
                &[&self.seat, &ids],
            )
            .await
            .map_err(unavailable)?
            .iter()
            .map(|r| (r.get(0), (r.get(1), r.get(2))))
            .collect();
        let mut left_out = Vec::new();
        let mut kept = Vec::new();
        for m in items {
            let revision = m.source.revision as i64;
            match current.get(&m.source.id) {
                _ if !standing.contains(&m.source) => left_out.push(m.source.clone()),
                None => return Err(refused(m)),
                Some((fallen, now)) if *fallen || revision < *now => {
                    left_out.push(m.source.clone());
                }
                Some((_, now)) if revision > *now => return Err(refused(m)),
                Some(_) => kept.push(m),
            }
        }
        let private: Vec<bool> = items.iter().map(|m| m.private).collect();
        let payloads: Vec<Value> = items
            .iter()
            .map(|m| json!(Stored::new(m.clone())))
            .collect();
        tx.execute(
            "INSERT INTO psyche_seat.memories(seat,owner,project,source,revision,private,working,payload)
             SELECT $1,$2,$3,n.source,n.revision,n.private,true,n.payload
             FROM unnest($4::text[],$5::bigint[],$6::bool[],$7::jsonb[])
                  AS n(source,revision,private,payload)
             JOIN psyche_seat.sources s
               ON (s.seat,s.id,s.revision)=($1,n.source,n.revision) AND s.fallen IS NULL
             WHERE n.source<>ALL($8)
             ON CONFLICT DO NOTHING",
            &[
                &self.seat,
                &self.owner,
                &self.project,
                &ids,
                &revisions,
                &private,
                &payloads,
                &left_out.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ],
        )
        .await
        .map_err(unavailable)?;
        // A repeat may meet later usage or an archived row. Keep those.
        let stored: BTreeMap<_, _> = self
            .rows(&tx, Some(&sources), false, None)
            .await?
            .into_iter()
            .map(|(row, _)| (row.stored.memory.source.clone(), row.stored.memory))
            .collect();
        for m in kept {
            if stored.get(&m.source) != Some(m) {
                return Err(refused(m));
            }
        }
        tx.commit().await.map_err(unavailable)?;
        Ok(left_out)
    }

    /// Apply many confirmed events, and the latest ranking of each memory, in
    /// short transactions. Memories that are not stored here, or were
    /// withdrawn, are skipped. Returns how many events were new. Repeating a
    /// call after an uncertain result counts nothing twice.
    pub async fn report(&self, events: &[Report], ranks: &[(Ref, LastRank)]) -> Result<usize> {
        let mut by_source: BTreeMap<Ref, (Vec<&Report>, Option<LastRank>)> = BTreeMap::new();
        for event in events {
            by_source
                .entry(event.source.clone())
                .or_default()
                .0
                .push(event);
        }
        for (source, rank) in ranks {
            let last = &mut by_source.entry(source.clone()).or_default().1;
            if last.is_none_or(|old| old.at <= rank.at) {
                *last = Some(*rank);
            }
        }
        let sources: Vec<Ref> = by_source.keys().cloned().collect();
        let mut counted = 0;
        for chunk in sources.chunks(CHUNK) {
            let standing: Vec<Ref> = self.standing(chunk).await?.into_iter().collect();
            let mut db = self.pool.get().await.map_err(unavailable)?;
            let tx = self.begin(&mut db, true).await?;
            let mut changed = Vec::new();
            for (mut row, _) in self.rows(&tx, Some(&standing), false, None).await? {
                let (events, rank) = &by_source[&row.stored.memory.source];
                let mut new = 0;
                for e in events {
                    new += usize::from(row.stored.apply(&e.event, e.signal, e.at));
                }
                let ranked = rank.is_some_and(|rank| row.stored.rank(rank));
                counted += new;
                if new > 0 || ranked {
                    changed.push(row);
                }
            }
            self.save(&tx, &changed).await?;
            tx.commit().await.map_err(unavailable)?;
        }
        Ok(counted)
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
        self.check(incoming())?;
        let is_due = |row: &Entry| row.stored.prunable(now);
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
                self.save(&tx, std::slice::from_ref(&row)).await?;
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
            self.save(&tx, std::slice::from_ref(&row)).await?;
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
            self.save(&tx, std::slice::from_ref(&row)).await?;
        }
        tx.commit().await.map_err(unavailable)?;
        Ok(changed)
    }
}
