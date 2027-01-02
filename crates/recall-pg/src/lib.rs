// SPDX-License-Identifier: AGPL-3.0-only
//! Rebuildable, owner-scoped PostgreSQL projection of the mind journal.
#![forbid(unsafe_code)]

use deadpool_postgres::{Object, Pool};
use psys_cognition::mind::{
    claim::{Moment, Ref, Span, Verdict},
    engine::peer::PeerEntry,
    ports::{
        Batch, Difference, EmbeddingSpace, Hit, Impact, IndexedLine, Inspection, Item,
        JournalDelta, Kept, Mark, Said, Scope, View, Walk,
    },
};
use psys_outlets::{BoxFuture, Owner, commit::Unsure};
use psys_storage::schema;
use serde_json::json;
use tokio_postgres::{NoTls, Row, types::ToSql};

mod history;
mod inspection;
pub mod memory;
mod peers;
mod search;
mod shadow;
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
    shadow_type: String,
    journal: Option<String>,
}

fn key(owner: &Owner) -> String {
    json!([owner.product(), owner.person(), owner.agent()]).to_string()
}

/// The item in the first two columns: its sequence number and its reference.
fn item(row: &Row) -> Result<Item, Unsure> {
    match row.get::<_, Option<i64>>(0) {
        Some(seq) => Ok(Item::Claim(seq.try_into().map_err(unsure)?)),
        None => serde_json::from_value(row.get(1))
            .map(Item::Said)
            .map_err(unsure),
    }
}

fn unsure(err: impl std::fmt::Display) -> Unsure {
    Unsure(err.to_string())
}

/// A connection whose answer somebody waits for. Recall gives up a search at its
/// deadline. PostgreSQL goes on with it, and whoever got the connection next would
/// wait for that. So stop the search, and let the pool open another connection.
struct Asking(Option<Object>);

impl Drop for Asking {
    fn drop(&mut self) {
        let Some(client) = self.0.take() else {
            return;
        };
        let search = client.cancel_token();
        drop(Object::take(client));
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move { search.cancel_query(NoTls).await });
        }
    }
}

impl PgView {
    /// Keep the rows of one seat journal apart from every other journal in this
    /// database. Record numbers and withdrawals only have meaning within one.
    #[must_use]
    pub fn with_journal(mut self, id: impl Into<String>) -> Self {
        self.journal = Some(id.into());
        self
    }

    /// The first width of an installed index, or `None` before the first install.
    pub async fn installed(pool: &Pool) -> Result<Option<i32>, Unsure> {
        let mut client = pool.get().await.map_err(unsure)?;
        schema::recall_dims(&mut client).await.map_err(unsure)
    }

    // Row security and the peer checks read the person and the agent by
    // position, so a journal can only follow them.
    fn key(&self, owner: &Owner) -> String {
        match &self.journal {
            None => key(owner),
            Some(id) => json!([owner.product(), owner.person(), owner.agent(), id]).to_string(),
        }
    }

    /// Name the vector types of this database. Identifiers cannot be bound.
    fn qualified(&self, sql: &str) -> String {
        sql.replace("@vector@", &self.vector_schema)
            .replace("@shadow@", &self.shadow_type)
    }

    async fn rows(&self, sql: &str, args: &[Param<'_>]) -> Result<Vec<Row>, Unsure> {
        let mut asking = Asking(Some(self.pool.get().await.map_err(unsure)?));
        let client = asking.0.as_ref().ok_or_else(|| unsure("no connection"))?;
        let qualified;
        let sql = if sql.contains("@vector@") {
            qualified = self.qualified(sql);
            &qualified
        } else {
            sql
        };
        let found = match client.prepare_cached(sql).await {
            Ok(statement) => client.query(&statement, args).await,
            Err(error) => Err(error),
        };
        // Answered, so the pool can have it back.
        asking.0.take();
        found.map_err(unsure)
    }

    /// Standing documents for which `gap` holds, in order of their reference.
    async fn gaps(
        &self,
        owner: &Owner,
        gap: &str,
        after: Option<&Item>,
        limit: usize,
    ) -> Result<Vec<Item>, Unsure> {
        let cursor = after.map_or(json!(null), write::reference);
        let sql = format!(
            "SELECT seq,ref FROM psyche_atropos.docs
             WHERE owner=$1 AND ref>$2 AND NOT fallen AND {gap} ORDER BY ref LIMIT $3"
        );
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let rows = self
            .rows(&sql, &[&self.key(owner), &cursor, &limit])
            .await?;
        rows.iter().map(item).collect()
    }

    /// Initialize once per database. This view reads and writes vectors of `dims`
    /// numbers. Each owner keeps the width of its first vector until cleared.
    pub async fn new(pool: Pool, dims: i32) -> Result<Self, Unsure> {
        let mut client = pool.get().await.map_err(unsure)?;
        let tx = client.transaction().await.map_err(unsure)?;
        let recall = schema::install_recall(&tx, dims).await.map_err(unsure)?;
        if recall.reorder {
            // Existing projections need the same effective order as a fresh replay.
            for row in tx
                .query(
                    "SELECT owner,array_agg(ref) FROM psyche_atropos.verdicts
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
        tx.commit().await.map_err(unsure)?;
        Ok(Self {
            pool,
            dims,
            vector_schema: recall.vector_schema,
            shadow_type: recall.shadow_type,
            journal: None,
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
        Box::pin(self.bind(self.key(owner), name, dims))
    }
    fn missing<'a>(
        &'a self,
        owner: &'a Owner,
        after: Option<&'a Item>,
        limit: usize,
    ) -> Reply<'a, Vec<Item>> {
        Box::pin(self.gaps(owner, "embedding IS NULL", after, limit))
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
                    "SELECT record,withdrawal FROM psyche_atropos.marks WHERE owner=$1",
                    &[&self.key(owner)],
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
                "SELECT ref,body->'stretch',body->>'session' FROM psyche_atropos.docs WHERE owner=$1 AND seq IS NULL AND NOT fallen
                 ORDER BY ref->>'id' COLLATE \"C\",ref->'revision'",
                &[&self.key(owner)],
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
                    "SELECT 1 FROM psyche_atropos.falls WHERE owner=$1 AND ref=ANY($2) LIMIT 1",
                    &[&self.key(owner), &keys],
                )
                .await?;
            Ok(!hits.is_empty())
        })
    }
    fn retired_records<'a>(&'a self, owner: &'a Owner) -> Reply<'a, Vec<u64>> {
        Box::pin(async move {
            self.rows(
                "SELECT split_part(ref->>'id', ':', 2) FROM psyche_atropos.falls
                 WHERE owner=$1 AND ref->>'id' ~ '^record:[0-9]+$' AND ref->'revision'='1'::jsonb",
                &[&self.key(owner)],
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
    fn bind_shadow<'a>(
        &'a self,
        owner: &'a Owner,
        name: &'a str,
        dims: usize,
    ) -> Reply<'a, EmbeddingSpace> {
        Box::pin(self.bind_second(owner, name, dims))
    }
    fn missing_shadow<'a>(
        &'a self,
        owner: &'a Owner,
        after: Option<&'a Item>,
        limit: usize,
    ) -> Reply<'a, Vec<Item>> {
        Box::pin(self.gaps(owner, "NOT shadowed", after, limit))
    }
    fn fill_shadow<'a>(
        &'a self,
        owner: &'a Owner,
        expected: Mark,
        vectors: &'a [(Item, Vec<f32>)],
    ) -> Reply<'a, bool> {
        Box::pin(self.fill_second(owner, expected, vectors))
    }
    fn by_shadow<'a>(
        &'a self,
        owner: &'a Owner,
        vector: &'a [f32],
        scope: Scope,
        limit: usize,
    ) -> Reply<'a, Vec<Hit>> {
        Box::pin(async move {
            let Some(vector) = shadow::unit(vector)? else {
                return Ok(vec![]);
            };
            self.search(owner, scope, limit, search::Path::Shadow, &[&vector])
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
            let query = write::storable(query);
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
            let refs: Vec<_> = seeds.iter().map(write::reference).collect();
            let names: Vec<_> = names.iter().map(|name| write::storable(name)).collect();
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
