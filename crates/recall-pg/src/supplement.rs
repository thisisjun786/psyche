// SPDX-License-Identifier: AGPL-3.0-only
use super::{EmbeddingSpace, Item, Mark, Owner, PgView, Row, Said, Unsure, peers, unsure, write};
use deadpool_postgres::Transaction;
use psys_outlets::embed::Space;
use serde_json::json;
use std::collections::HashSet;

impl PgView {
    pub(super) async fn bind(
        &self,
        owner: String,
        name: &str,
        dims: usize,
    ) -> Result<EmbeddingSpace, Unsure> {
        if name.is_empty() || usize::try_from(self.dims) != Ok(dims) {
            return Ok(EmbeddingSpace::RebuildRequired);
        }
        // A bound owner needs no write lock, even while a follower is filling a page.
        if let Some(space) = self.space(&owner).await? {
            return Ok(if space.name == name && space.dims == dims {
                EmbeddingSpace::Compatible
            } else {
                EmbeddingSpace::RebuildRequired
            });
        }
        let mut client = self.pool.get().await.map_err(unsure)?;
        let tx = client.transaction().await.map_err(unsure)?;
        tx.query_one(write::LOCK, &[&owner]).await.map_err(unsure)?;
        if tx
            .execute(
                "UPDATE psyche_atropos.marks SET embedding_model=$2,embedding_dims=$3
            WHERE owner=$1 AND ((embedding_model=$2 AND embedding_dims=$3) OR
            (embedding_model IS NULL AND NOT EXISTS (
                SELECT FROM psyche_atropos.docs WHERE owner=$1 AND embedding IS NOT NULL)))",
                &[&owner, &name, &self.dims],
            )
            .await
            .map_err(unsure)?
            != 1
        {
            tx.rollback().await.map_err(unsure)?;
            return Ok(EmbeddingSpace::RebuildRequired);
        }
        tx.commit().await.map_err(unsure)?;
        Ok(EmbeddingSpace::Compatible)
    }

    /// The space that holds this owner's vectors, if a model was bound to it.
    pub async fn bound(&self, owner: &Owner) -> Result<Option<Space>, Unsure> {
        self.space(&self.key(owner)).await
    }

    async fn space(&self, owner: &str) -> Result<Option<Space>, Unsure> {
        let rows = self
            .rows(
                "SELECT embedding_model,
                    coalesce(embedding_dims,(SELECT dims FROM psyche_atropos.config))
                 FROM psyche_atropos.marks WHERE owner=$1 AND embedding_model IS NOT NULL",
                &[&owner],
            )
            .await?;
        let space = |row: &Row| {
            Ok(Space {
                name: row.get(0),
                dims: usize::try_from(row.get::<_, i32>(1)).map_err(unsure)?,
            })
        };
        rows.first().map(space).transpose()
    }

    /// Settle the owner's width with the first vector and refuse any other. The
    /// caller holds the owner's lock.
    pub(super) async fn settle_width(
        &self,
        tx: &Transaction<'_>,
        owner: &str,
    ) -> Result<(), Unsure> {
        let settled = tx
            .execute(
                "UPDATE psyche_atropos.marks SET embedding_dims=$2
                 WHERE owner=$1 AND $2=coalesce(embedding_dims,
                    CASE WHEN embedding_model IS NOT NULL OR EXISTS (
                        SELECT FROM psyche_atropos.docs WHERE owner=$1 AND embedding IS NOT NULL)
                    THEN (SELECT dims FROM psyche_atropos.config) END,$2)",
                &[&owner, &self.dims],
            )
            .await
            .map_err(unsure)?;
        if settled != 1 {
            return Err(unsure("the owner's vectors have another dimension"));
        }
        Ok(())
    }

    pub(super) async fn fill(
        &self,
        identity: &Owner,
        expected: Mark,
        lines: &[Said],
        vectors: &[(Item, Vec<f32>)],
    ) -> Result<bool, Unsure> {
        let mut client = self.pool.get().await.map_err(unsure)?;
        let tx = client.transaction().await.map_err(unsure)?;
        let owner = self.key(identity);
        let row = tx.query_one(write::LOCK, &[&owner]).await.map_err(unsure)?;
        if write::mark(&row)? != expected {
            tx.rollback().await.map_err(unsure)?;
            return Ok(false);
        }
        if !lines.is_empty() {
            let bodies: Vec<_> = lines.iter().map(write::line).collect();
            tx.execute(
                "INSERT INTO psyche_atropos.docs(owner,ref,body,known,uttered,names,evidence,parents,words)
                 SELECT $1,b->'source',b,(b->>'at')::bigint,(b->>'at')::bigint,'{}','{}','{}',
                        to_tsvector('simple',b->>'text')
                 FROM unnest($2::jsonb[]) b WHERE NOT EXISTS (
                     SELECT FROM psyche_atropos.falls WHERE owner=$1 AND ref->>'id'=b#>>'{source,id}')
                 ON CONFLICT (owner,ref) DO NOTHING",
                &[&owner, &bodies],
            ).await.map_err(unsure)?;
        }
        if write::retire_older(&tx, &owner, lines.iter()).await? && row.get(2) {
            peers::purge(&tx, &owner, identity.agent()).await?;
        }
        let mut seen = HashSet::new();
        let mut keys = Vec::new();
        let mut values = Vec::new();
        for (item, v) in vectors {
            if v.iter().all(|x| *x == 0.) || !seen.insert(item) {
                continue;
            }
            self.check(v)?;
            let (r, claim) = match item {
                Item::Claim(n) => (write::record(*n), true),
                Item::Said(r) => (json!(r), false),
            };
            keys.push(json!({"r":r,"claim":claim,"pos":values.len()+1}));
            values.extend_from_slice(v);
        }
        if !keys.is_empty() {
            self.settle_width(&tx, &owner).await?;
            tx.execute(
                &*include_str!("fill.sql").replace("@vector@", &self.vector_schema),
                &[&owner, &json!(keys), &values, &self.dims],
            )
            .await
            .map_err(unsure)?;
        }
        tx.commit().await.map_err(unsure)?;
        Ok(true)
    }
}
