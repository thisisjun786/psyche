// SPDX-License-Identifier: AGPL-3.0-only
//! The second vector of each document, of a model on this computer, and the
//! moves between the two indexes. Both change only under the owner's lock.
use super::{EmbeddingSpace, Item, Mark, Owner, PgView, Unsure, unsure, write};
use psys_outlets::embed::Space;
use psys_storage::schema::SHADOW_DIMS;
use serde_json::json;
use std::collections::HashSet;

/// The same direction with length one, which fits the small numbers of
/// `halfvec`. `None` for a vector without a direction.
pub(super) fn unit(vector: &[f32]) -> Result<Option<Vec<f32>>, Unsure> {
    if vector.is_empty() {
        return Ok(None);
    }
    if vector.len() != SHADOW_DIMS || !vector.iter().all(|x| x.is_finite()) {
        return Err(unsure("expected a finite vector of the shadow's dimension"));
    }
    let squares = vector.iter().map(|x| f64::from(*x).powi(2));
    let length = squares.sum::<f64>().sqrt();
    Ok((length > 0.).then(|| {
        let scaled = vector.iter().map(|x| (f64::from(*x) / length) as f32);
        scaled.collect()
    }))
}

impl PgView {
    /// The model that the owner's shadow vectors come from.
    pub async fn shadow(&self, owner: &Owner) -> Result<Option<Space>, Unsure> {
        let sql = "SELECT shadow_model FROM psyche_atropos.marks
            WHERE owner=$1 AND shadow_model IS NOT NULL";
        let rows = self.rows(sql, &[&self.key(owner)]).await?;
        Ok(rows.first().map(|row| Space {
            name: row.get(0),
            dims: SHADOW_DIMS,
        }))
    }

    pub(super) async fn bind_second(
        &self,
        owner: &Owner,
        name: &str,
        dims: usize,
    ) -> Result<EmbeddingSpace, Unsure> {
        if name.is_empty() || dims != SHADOW_DIMS {
            return Ok(EmbeddingSpace::RebuildRequired);
        }
        // A bound owner needs no write lock, as with the main index.
        let mut bound = self.shadow(owner).await?;
        if bound.is_none() {
            let mut client = self.pool.get().await.map_err(unsure)?;
            let tx = client.transaction().await.map_err(unsure)?;
            let key = self.key(owner);
            tx.query_one(write::LOCK, &[&key]).await.map_err(unsure)?;
            tx.execute(
                "UPDATE psyche_atropos.marks SET shadow_model=$2
                 WHERE owner=$1 AND shadow_model IS NULL",
                &[&key, &name],
            )
            .await
            .map_err(unsure)?;
            tx.commit().await.map_err(unsure)?;
            drop(client);
            bound = self.shadow(owner).await?;
        }
        Ok(if bound.is_some_and(|space| space.name == name) {
            EmbeddingSpace::Compatible
        } else {
            EmbeddingSpace::RebuildRequired
        })
    }

    pub(super) async fn fill_second(
        &self,
        owner: &Owner,
        expected: Mark,
        vectors: &[(Item, Vec<f32>)],
    ) -> Result<bool, Unsure> {
        let mut seen = HashSet::new();
        let mut keys = Vec::new();
        let mut values = Vec::new();
        for (item, vector) in vectors {
            let Some(vector) = unit(vector)?.filter(|_| seen.insert(item)) else {
                continue;
            };
            let claim = matches!(item, Item::Claim(_));
            keys.push(json!({"r":write::reference(item),"claim":claim,"pos":values.len()+1}));
            values.extend(vector);
        }
        let owner = self.key(owner);
        let mut client = self.pool.get().await.map_err(unsure)?;
        let tx = client.transaction().await.map_err(unsure)?;
        let row = tx.query_one(write::LOCK, &[&owner]).await.map_err(unsure)?;
        if write::mark(&row)? != expected {
            tx.rollback().await.map_err(unsure)?;
            return Ok(false);
        }
        if !keys.is_empty() {
            let width = i32::try_from(SHADOW_DIMS).map_err(unsure)?;
            tx.execute(
                &*self.qualified(include_str!("fill_shadow.sql")),
                &[&owner, &json!(keys), &values, &width],
            )
            .await
            .map_err(unsure)?;
        }
        tx.commit().await.map_err(unsure)?;
        Ok(true)
    }

    /// Give the main index to another model, in one transaction. Its vectors
    /// move to the shadow if they come from `shadow`, and are dropped otherwise.
    /// Every text, mark and shadow vector stays. No other session may be using
    /// the owner's index.
    pub async fn replace_model(
        &self,
        owner: &Owner,
        name: &str,
        shadow: Option<&Space>,
    ) -> Result<(), Unsure> {
        let before = self.bound(owner).await?;
        let keeps =
            shadow.filter(|space| before.as_ref() == Some(*space) && space.dims == SHADOW_DIMS);
        let owner = self.key(owner);
        let mut client = self.pool.get().await.map_err(unsure)?;
        let tx = client.transaction().await.map_err(unsure)?;
        tx.query_one(write::LOCK, &[&owner]).await.map_err(unsure)?;
        if let Some(space) = keeps {
            let bound = tx
                .execute(
                    "UPDATE psyche_atropos.marks SET shadow_model=$2
                     WHERE owner=$1 AND coalesce(shadow_model,$2)=$2",
                    &[&owner, &space.name],
                )
                .await
                .map_err(unsure)?;
            if bound == 1 {
                tx.execute(
                    &*self.qualified(include_str!("move_to_shadow.sql")),
                    &[&owner],
                )
                .await
                .map_err(unsure)?;
            }
        }
        for sql in [
            "DELETE FROM psyche_atropos.live_vectors WHERE owner=$1",
            "UPDATE psyche_atropos.docs SET embedding=NULL WHERE owner=$1 AND embedding IS NOT NULL",
        ] {
            tx.execute(sql, &[&owner]).await.map_err(unsure)?;
        }
        tx.execute(
            "UPDATE psyche_atropos.marks SET embedding_model=$2,embedding_dims=$3 WHERE owner=$1",
            &[&owner, &name, &self.dims],
        )
        .await
        .map_err(unsure)?;
        tx.commit().await.map_err(unsure)
    }

    /// Give the shadow index to another model and empty it. The main index
    /// stays as it is. No other session may be using the owner's index.
    pub async fn replace_shadow(&self, owner: &Owner, name: &str) -> Result<(), Unsure> {
        let owner = self.key(owner);
        let mut client = self.pool.get().await.map_err(unsure)?;
        let tx = client.transaction().await.map_err(unsure)?;
        tx.query_one(write::LOCK, &[&owner]).await.map_err(unsure)?;
        for sql in [
            "DELETE FROM psyche_atropos.shadow_vectors WHERE owner=$1",
            "UPDATE psyche_atropos.docs SET shadowed=false WHERE owner=$1 AND shadowed",
        ] {
            tx.execute(sql, &[&owner]).await.map_err(unsure)?;
        }
        tx.execute(
            "UPDATE psyche_atropos.marks SET shadow_model=$2 WHERE owner=$1",
            &[&owner, &name],
        )
        .await
        .map_err(unsure)?;
        tx.commit().await.map_err(unsure)
    }
}
