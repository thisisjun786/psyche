// SPDX-License-Identifier: MIT
//! Rebuild disposable search indexes under the same locks as withdrawal replay.
use super::{Error, Plan, Result, Review, postgres};
use tokio_postgres::{Client, Transaction};

// PostgreSQL may still index the versions erased in the importing transaction.
// Invisible near neighbours can consume the entire HNSW search budget. Rebuild
// under a fresh snapshot before releasing the publication marker, including
// on retry after an uncertain commit. The host still has the target offline.
pub(super) async fn finalize(target: &mut Client, plan: &Plan, review: Review) -> Result<()> {
    let tx = target.transaction().await?;
    postgres::configure(&tx).await?;
    plan.lock_tables(&tx, "ACCESS EXCLUSIVE").await?;
    let restored = plan.registered(&tx, "ACCESS EXCLUSIVE", None).await?;
    restored.finish_search(&tx, review).await?;
    tx.commit().await?;
    Ok(())
}

impl Plan {
    pub(super) async fn finish_search(&self, tx: &Transaction<'_>, review: Review) -> Result<()> {
        self.rebuild_search(tx).await?;
        if tx
            .execute(
                "UPDATE psyche_seat.restore_receipt SET ready=true WHERE review=$1",
                &[&review.0],
            )
            .await?
            != 1
        {
            return Err(Error::ReviewRequired);
        }
        Ok(())
    }

    pub(super) async fn rebuild_search(&self, tx: &Transaction<'_>) -> Result<()> {
        let tables: Vec<_> = self.tables.iter().map(|t| t.name.as_str()).collect();
        for index in tx.query(include_str!("search.sql"), &[&tables]).await? {
            let name: &str = index.try_get(0)?;
            // Replace our own tokenizer even on a rehearsal copy. A name
            // collision on another table must fail the restore, never alter it.
            let action = if index.try_get("built_in")? {
                "DROP INDEX"
            } else {
                "REINDEX INDEX"
            };
            tx.batch_execute(&format!("{action} {name}")).await?;
        }

        // MemoryBook works without an index on first installation. Build it
        // even when the backup predates the index. Keep private terms out of
        // planner statistics just like the original payload.
        let terms = include_str!("../../../recall-pg/src/memory_terms.sql")
            .replace("@text@", "payload->'memory'->>'text'");
        tx.batch_execute(&format!(
            "CREATE INDEX memory_words ON psyche_seat.memories
             USING gin(to_tsvector('simple',{terms})) WHERE payload IS NOT NULL;
             ALTER INDEX psyche_seat.memory_words ALTER COLUMN 1 SET STATISTICS 0"
        ))
        .await?;
        Ok(())
    }
}
