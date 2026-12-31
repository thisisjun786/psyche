// SPDX-License-Identifier: AGPL-3.0-only
use super::{EmbeddingSpace, Item, Mark, Owner, PgView, Said, Unsure, peers, unsure, write};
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
        if let Some(row) = self
            .rows(
                "SELECT embedding_model FROM psyche_atropos.marks
            WHERE owner=$1 AND embedding_model IS NOT NULL",
                &[&owner],
            )
            .await?
            .first()
        {
            return if row.get::<_, &str>(0) == name {
                Ok(EmbeddingSpace::Compatible)
            } else {
                Ok(EmbeddingSpace::RebuildRequired)
            };
        }
        let mut client = self.pool.get().await.map_err(unsure)?;
        let tx = client.transaction().await.map_err(unsure)?;
        tx.query_one(write::LOCK, &[&owner]).await.map_err(unsure)?;
        if tx
            .execute(
                "UPDATE psyche_atropos.marks SET embedding_model=$2 WHERE owner=$1 AND
            (embedding_model=$2 OR (embedding_model IS NULL AND NOT EXISTS (
                SELECT FROM psyche_atropos.docs WHERE owner=$1 AND embedding IS NOT NULL)))",
                &[&owner, &name],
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
