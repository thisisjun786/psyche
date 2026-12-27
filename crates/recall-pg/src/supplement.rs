// SPDX-License-Identifier: MIT
use super::{Item, Mark, PgView, Said, Unsure, unsure, write};
use serde_json::json;
use std::collections::HashSet;

impl PgView {
    pub(super) async fn fill(
        &self,
        owner: String,
        expected: Mark,
        lines: &[Said],
        vectors: &[(Item, Vec<f32>)],
    ) -> Result<bool, Unsure> {
        let mut client = self.pool.get().await.map_err(unsure)?;
        let tx = client.transaction().await.map_err(unsure)?;
        let row = tx.query_one(write::LOCK, &[&owner]).await.map_err(unsure)?;
        if write::mark(&row)? != expected {
            tx.rollback().await.map_err(unsure)?;
            return Ok(false);
        }
        if !lines.is_empty() {
            let bodies: Vec<_> = lines.iter().map(write::line).collect();
            tx.execute(
                "INSERT INTO psyche_recall.docs(owner,ref,body,known,uttered,names,evidence,parents,words)
                 SELECT $1,b->'source',b,(b->>'at')::bigint,(b->>'at')::bigint,'{}','{}','{}',
                        to_tsvector('simple',b->>'text')
                 FROM unnest($2::jsonb[]) b WHERE NOT EXISTS (
                     SELECT FROM psyche_recall.falls WHERE owner=$1 AND ref->>'id'=b#>>'{source,id}')
                 ON CONFLICT (owner,ref) DO NOTHING",
                &[&owner, &bodies],
            ).await.map_err(unsure)?;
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
