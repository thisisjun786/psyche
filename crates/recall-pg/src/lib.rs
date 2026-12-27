// SPDX-License-Identifier: MIT
//! Rebuildable, owner-scoped PostgreSQL projection of the mind journal.
#![forbid(unsafe_code)]

use deadpool_postgres::Pool;
use psyche_cognition::mind::{
    claim::{Moment, Ref, Span, Verdict},
    engine::peer::PeerEntry,
    ports::{
        Batch, Difference, EmbeddingSpace, Hit, Impact, IndexedLine, Inspection, Item,
        JournalDelta, Kept, Mark, Said, Scope, View, Walk,
    },
};
use psyche_outlets::{BoxFuture, Owner, commit::Unsure};
use serde_json::json;
use tokio_postgres::{Row, types::ToSql};

mod history;
mod inspection;
pub mod memory;
mod peers;
mod search;
mod supplement;
mod write;

type Reply<'a, T> = BoxFuture<'a, Result<T, Unsure>>;
type Param<'a> = &'a (dyn ToSql + Sync);

fn number(value: u64) -> Result<i64, Unsure> {
    i64::try_from(value).map_err(unsure)
}

pub struct PgView {
    pool: Pool,
    dims: i32,
    vector_schema: String,
}

fn key(owner: &Owner) -> String {
    json!([owner.product(), owner.person(), owner.agent()]).to_string()
}

fn unsure(err: impl std::fmt::Display) -> Unsure {
    Unsure(err.to_string())
}

impl PgView {
    async fn rows(&self, sql: &str, args: &[Param<'_>]) -> Result<Vec<Row>, Unsure> {
        let client = self.pool.get().await.map_err(unsure)?;
        let qualified;
        let sql = if sql.contains("@vector@") {
            qualified = sql.replace("@vector@", &self.vector_schema);
            &qualified
        } else {
            sql
        };
        let stmt = client.prepare_cached(sql).await.map_err(unsure)?;
        client.query(&stmt, args).await.map_err(unsure)
    }

    /// Initialize once per database. All owners use the same embedding dimension.
    pub async fn new(pool: Pool, dims: i32) -> Result<Self, Unsure> {
        let mut client = pool.get().await.map_err(unsure)?;
        let tx = client.transaction().await.map_err(unsure)?;
        tx.batch_execute(
            "SELECT pg_catalog.pg_advisory_xact_lock(733621904);
                          SET LOCAL search_path = pg_catalog;
                          CREATE EXTENSION IF NOT EXISTS vector WITH SCHEMA public;",
        )
        .await
        .map_err(unsure)?;
        // Identifiers cannot be bound. PostgreSQL quotes the installed namespace.
        let vector_schema: String = tx
            .query_one(
                "SELECT pg_catalog.quote_ident(n.nspname)
             FROM pg_catalog.pg_extension e JOIN pg_catalog.pg_namespace n ON n.oid=e.extnamespace
             WHERE e.extname='vector'",
                &[],
            )
            .await
            .map_err(unsure)?
            .get(0);
        if !tx
            .query_one(
                "SELECT to_regclass('psyche_recall.config') IS NOT NULL",
                &[],
            )
            .await
            .map_err(unsure)?
            .get::<_, bool>(0)
        {
            tx.batch_execute(
                &include_str!("../migrations/001.sql").replace("@vector@", &vector_schema),
            )
            .await
            .map_err(unsure)?;
            tx.execute(
                "INSERT INTO psyche_recall.config(dims) VALUES ($1)",
                &[&dims],
            )
            .await
            .map_err(unsure)?;
        }
        let stored: i32 = tx
            .query_one("SELECT dims FROM psyche_recall.config", &[])
            .await
            .map_err(unsure)?
            .get(0);
        if dims != stored {
            return Err(unsure("embedding dimension differs from existing view"));
        }
        if !tx
            .query_one(
                "SELECT to_regclass('psyche_recall.verdicts') IS NOT NULL",
                &[],
            )
            .await
            .map_err(unsure)?
            .get::<_, bool>(0)
        {
            tx.batch_execute(include_str!("../migrations/002.sql"))
                .await
                .map_err(unsure)?;
        }
        if !tx
            .query_one(
                "SELECT to_regclass('psyche_recall.live_vectors') IS NOT NULL",
                &[],
            )
            .await
            .map_err(unsure)?
            .get::<_, bool>(0)
        {
            tx.batch_execute(
                &include_str!("../migrations/003.sql").replace("@vector@", &vector_schema),
            )
            .await
            .map_err(unsure)?;
        }
        if !tx.query_one(
            "SELECT EXISTS(SELECT FROM pg_catalog.pg_attribute
             WHERE attrelid='psyche_recall.live_vectors'::regclass AND attname='known' AND NOT attisdropped)",
            &[],
        ).await.map_err(unsure)?.get::<_, bool>(0) {
            tx.batch_execute(include_str!("../migrations/004.sql"))
                .await
                .map_err(unsure)?;
        }
        if !tx
            .query_one(
                "SELECT to_regprocedure('psyche_recall.erase_doc()') IS NOT NULL",
                &[],
            )
            .await
            .map_err(unsure)?
            .get::<_, bool>(0)
        {
            tx.batch_execute(include_str!("../migrations/005.sql"))
                .await
                .map_err(unsure)?;
        }
        if !tx
            .query_one(
                "SELECT to_regclass('psyche_recall.relations') IS NOT NULL",
                &[],
            )
            .await
            .map_err(unsure)?
            .get::<_, bool>(0)
        {
            tx.batch_execute(include_str!("../migrations/006.sql"))
                .await
                .map_err(unsure)?;
        }
        if !tx
            .query_one(
                "SELECT EXISTS(SELECT FROM pg_catalog.pg_constraint
             WHERE conrelid='psyche_recall.docs'::regclass AND conname='line_origin')",
                &[],
            )
            .await
            .map_err(unsure)?
            .get::<_, bool>(0)
        {
            tx.batch_execute(include_str!("../migrations/007.sql"))
                .await
                .map_err(unsure)?;
        }
        if !tx.query_one(
            "SELECT EXISTS(SELECT FROM pg_catalog.pg_attribute
             WHERE attrelid='psyche_recall.relations'::regclass AND attname='fiction' AND NOT attisdropped)",
            &[],
        ).await.map_err(unsure)?.get::<_,bool>(0) {
            tx.batch_execute(include_str!("../migrations/008.sql"))
                .await
                .map_err(unsure)?;
        }
        if !tx
            .query_one(
                "SELECT to_regclass('psyche_recall.missing_vectors') IS NOT NULL",
                &[],
            )
            .await
            .map_err(unsure)?
            .get::<_, bool>(0)
        {
            tx.batch_execute(include_str!("../migrations/009.sql"))
                .await
                .map_err(unsure)?;
        }
        if !tx
            .query_one(
                "SELECT to_regprocedure('psyche_recall.restricted(text,boolean)') IS NOT NULL",
                &[],
            )
            .await
            .map_err(unsure)?
            .get::<_, bool>(0)
        {
            tx.batch_execute(include_str!("../migrations/010_lineage_visibility.sql"))
                .await
                .map_err(unsure)?;
            // Existing projections need the same effective order as a fresh replay.
            for row in tx
                .query(
                    "SELECT owner,array_agg(ref) FROM psyche_recall.verdicts
                 WHERE standing->>'replaces'='changed' GROUP BY owner",
                    &[],
                )
                .await
                .map_err(unsure)?
            {
                let refs: Vec<serde_json::Value> = row.get(1);
                write::refresh(&tx, row.get(0), &refs, &[]).await?;
            }
        }
        if !tx
            .query_one(
                "SELECT EXISTS(SELECT FROM pg_catalog.pg_constraint
                 WHERE conrelid='psyche_recall.docs'::regclass AND conname='searchable_document_kind')",
                &[],
            )
            .await
            .map_err(unsure)?
            .get::<_, bool>(0)
        {
            tx.batch_execute(include_str!("../migrations/011_authority_hypothesis.sql"))
                .await
                .map_err(unsure)?;
        }
        if !tx
            .query_one(
                "SELECT to_regclass('psyche_recall.peer_entries') IS NOT NULL",
                &[],
            )
            .await
            .map_err(unsure)?
            .get::<_, bool>(0)
        {
            tx.batch_execute(include_str!("../migrations/012_peer_entries.sql"))
                .await
                .map_err(unsure)?;
        }
        tx.commit().await.map_err(unsure)?;
        Ok(Self {
            pool,
            dims,
            vector_schema,
        })
    }
}

impl View for PgView {
    fn bind_embedding<'a>(
        &'a self,
        owner: &'a Owner,
        name: &'a str,
        dims: usize,
    ) -> Reply<'a, EmbeddingSpace> {
        Box::pin(self.bind(key(owner), name, dims))
    }
    fn missing<'a>(
        &'a self,
        owner: &'a Owner,
        after: Option<&'a Item>,
        limit: usize,
    ) -> Reply<'a, Vec<Item>> {
        Box::pin(async move {
            let cursor = match after {
                None => json!(null),
                Some(Item::Claim(seq)) => write::record(*seq),
                Some(Item::Said(r)) => json!(r),
            };
            self.rows("SELECT seq,ref FROM psyche_recall.docs
                WHERE owner=$1 AND ref>$2 AND NOT fallen AND embedding IS NULL ORDER BY ref LIMIT $3",
                &[&key(owner), &cursor, &i64::try_from(limit).unwrap_or(i64::MAX)]).await?
                .into_iter().map(|row| match row.get::<_,Option<i64>>(0) {
                    Some(seq) => Ok(Item::Claim(seq.try_into().map_err(unsure)?)),
                    None => serde_json::from_value(row.get(1)).map(Item::Said).map_err(unsure),
                }).collect()
        })
    }
    fn walk<'a>(
        &'a self,
        o: &'a Owner,
        w: Walk<'a>,
        at: Moment,
        steps: u8,
        r: Inspection,
    ) -> Reply<'a, Vec<(String, u8)>> {
        Box::pin(self.distances(o, w, at, steps, r))
    }
    fn differences<'a>(
        &'a self,
        o: &'a Owner,
        s: &'a str,
        r: Inspection,
    ) -> Reply<'a, Vec<Difference>> {
        Box::pin(async move {
            let rows = self
                .inspect(o, r, include_str!("differences.sql"), &[&s, &r.fiction])
                .await?;
            Ok(rows
                .iter()
                .map(|row| (row.get(3), row.get(4), row.get(5)))
                .collect())
        })
    }
    fn overlaps<'a>(
        &'a self,
        o: &'a Owner,
        p: &'a [&'a str],
        r: Inspection,
    ) -> Reply<'a, Vec<(u64, u64)>> {
        Box::pin(async move {
            self.inspect(o, r, include_str!("overlaps.sql"), &[&p, &r.fiction])
                .await?
                .iter()
                .map(|row| Ok((inspection::id(row, 3)?, inspection::id(row, 4)?)))
                .collect()
        })
    }
    fn shared<'a>(
        &'a self,
        o: &'a Owner,
        seeds: &'a [u64],
        r: Inspection,
    ) -> Reply<'a, Vec<(u64, usize)>> {
        Box::pin(async move {
            let ids = seeds
                .iter()
                .copied()
                .map(number)
                .collect::<Result<Vec<_>, _>>()?;
            self.inspect(o, r, include_str!("shared.sql"), &[&ids, &r.fiction])
                .await?
                .iter()
                .map(|row| {
                    Ok((
                        inspection::id(row, 3)?,
                        usize::try_from(inspection::id(row, 4)?).map_err(unsure)?,
                    ))
                })
                .collect()
        })
    }
    fn preview<'a>(&'a self, o: &'a Owner, s: &'a Ref, r: Inspection) -> Reply<'a, Impact> {
        Box::pin(self.impact(o, s, r))
    }
    fn mark<'a>(&'a self, owner: &'a Owner) -> Reply<'a, Mark> {
        Box::pin(async move {
            let rows = self
                .rows(
                    "SELECT record,withdrawal FROM psyche_recall.marks WHERE owner=$1",
                    &[&key(owner)],
                )
                .await?;
            rows.first()
                .map(write::mark)
                .transpose()
                .map(Option::unwrap_or_default)
        })
    }
    fn clear<'a>(&'a self, owner: &'a Owner) -> Reply<'a, ()> {
        Box::pin(self.clear_owner(owner))
    }
    fn peer_entries<'a>(
        &'a self,
        owner: &'a Owner,
        target: &'a str,
    ) -> Reply<'a, Option<Vec<(u64, PeerEntry)>>> {
        Box::pin(self.peers(owner, target))
    }
    fn apply<'a>(&'a self, owner: &'a Owner, batch: &'a Batch) -> Reply<'a, ()> {
        Box::pin(async move { self.store(owner, batch, None).await.map(|_| ()) })
    }
    fn apply_journal<'a>(
        &'a self,
        owner: &'a Owner,
        batch: &'a Batch,
        delta: &'a JournalDelta,
    ) -> Reply<'a, bool> {
        Box::pin(self.store(owner, batch, Some(delta)))
    }
    fn indexed_lines<'a>(&'a self, owner: &'a Owner) -> Reply<'a, Vec<IndexedLine>> {
        Box::pin(async move {
            self.rows(
                "SELECT ref,body->'stretch',body->>'session' FROM psyche_recall.docs WHERE owner=$1 AND seq IS NULL AND NOT fallen
                 ORDER BY ref->>'id' COLLATE \"C\",ref->'revision'",
                &[&key(owner)],
            )
            .await?
            .iter()
            .map(|row| {
                let source = serde_json::from_value(row.get(0)).map_err(unsure)?;
                let stretch = row.get::<_, Option<serde_json::Value>>(1).map(serde_json::from_value).transpose().map_err(unsure)?;
                Ok((source, row.try_get(2).map_err(unsure)?, stretch))
            })
            .collect()
        })
    }
    fn has_retired<'a>(&'a self, owner: &'a Owner, sources: &'a [Ref]) -> Reply<'a, bool> {
        Box::pin(async move {
            let keys: Vec<_> = sources
                .iter()
                .flat_map(|r| [json!(r), json!({"retired":r})])
                .collect();
            let hits = self
                .rows(
                    "SELECT 1 FROM psyche_recall.falls WHERE owner=$1 AND ref=ANY($2) LIMIT 1",
                    &[&key(owner), &keys],
                )
                .await?;
            Ok(!hits.is_empty())
        })
    }
    fn retired_records<'a>(&'a self, owner: &'a Owner) -> Reply<'a, Vec<u64>> {
        Box::pin(async move {
            self.rows(
                "SELECT split_part(ref->>'id', ':', 2) FROM psyche_recall.falls
                 WHERE owner=$1 AND ref->>'id' ~ '^record:[0-9]+$' AND ref->'revision'='1'::jsonb",
                &[&key(owner)],
            )
            .await?
            .iter()
            .map(|row| row.get::<_, &str>(0).parse().map_err(unsure))
            .collect()
        })
    }
    fn retire<'a>(
        &'a self,
        owner: &'a Owner,
        expected: Mark,
        sources: &'a [Ref],
    ) -> Reply<'a, bool> {
        Box::pin(self.retire_sources(owner, expected, sources))
    }
    fn supplement<'a>(
        &'a self,
        owner: &'a Owner,
        expected: Mark,
        lines: &'a [Said],
        vectors: &'a [(Item, Vec<f32>)],
    ) -> Reply<'a, bool> {
        Box::pin(self.fill(owner, expected, lines, vectors))
    }
    fn claims_at<'a>(
        &'a self,
        owner: &'a Owner,
        seqs: &'a [u64],
        known_by: Option<Moment>,
    ) -> Reply<'a, Vec<Kept>> {
        Box::pin(self.kept(owner, seqs, history::Read::Raw, known_by))
    }
    fn recallable_at<'a>(
        &'a self,
        owner: &'a Owner,
        seqs: &'a [u64],
        known_by: Option<Moment>,
    ) -> Reply<'a, Vec<Kept>> {
        Box::pin(self.kept(owner, seqs, history::Read::Recall, known_by))
    }
    fn versions<'a>(&'a self, owner: &'a Owner, seq: u64) -> Reply<'a, Vec<Kept>> {
        Box::pin(async move {
            self.kept(owner, &[seq], history::Read::Versions, None)
                .await
        })
    }
    fn verdicts<'a>(&'a self, owner: &'a Owner, seqs: &'a [u64]) -> Reply<'a, Vec<(u64, Verdict)>> {
        Box::pin(self.decisions(owner, seqs))
    }
    fn lines<'a>(&'a self, owner: &'a Owner, of: &'a [Ref], around: usize) -> Reply<'a, Vec<Said>> {
        Box::pin(self.context(owner, of, around))
    }
    fn by_meaning<'a>(
        &'a self,
        owner: &'a Owner,
        vector: &'a [f32],
        scope: Scope,
        limit: usize,
    ) -> Reply<'a, Vec<Hit>> {
        Box::pin(async move {
            if vector.is_empty() || vector.iter().all(|x| *x == 0.) {
                return Ok(vec![]);
            }
            self.check(vector)?;
            self.search(owner, scope, limit, search::Path::Meaning, &[&vector])
                .await
        })
    }
    fn by_words<'a>(
        &'a self,
        owner: &'a Owner,
        query: &'a str,
        scope: Scope,
        limit: usize,
    ) -> Reply<'a, Vec<Hit>> {
        Box::pin(async move {
            self.search(owner, scope, limit, search::Path::Words, &[&query])
                .await
        })
    }
    fn by_links<'a>(
        &'a self,
        owner: &'a Owner,
        seeds: &'a [Item],
        names: &'a [String],
        scope: Scope,
        limit: usize,
    ) -> Reply<'a, Vec<Hit>> {
        Box::pin(async move {
            let refs: Vec<_> = seeds
                .iter()
                .map(|s| match s {
                    Item::Claim(n) => write::record(*n),
                    Item::Said(r) => json!(r),
                })
                .collect();
            self.search(owner, scope, limit, search::Path::Links, &[&refs, &names])
                .await
        })
    }
    fn by_time<'a>(
        &'a self,
        owner: &'a Owner,
        span: Span,
        scope: Scope,
        limit: usize,
    ) -> Reply<'a, Vec<Hit>> {
        Box::pin(async move {
            let Some((start, last)) = search::bounds(span) else {
                return Ok(vec![]);
            };
            self.search(owner, scope, limit, search::Path::Time, &[&start, &last])
                .await
        })
    }
}
