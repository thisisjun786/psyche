// SPDX-License-Identifier: AGPL-3.0-only
//! Protect the product's own materializations in the transaction that
//! withdraws a source. The product installs these after migration or restore.
use super::{Plan, Result, postgres};
use tokio_postgres::{Client, Transaction};

impl Plan {
    /// Install the complete product plan on the offline database before use.
    /// The writer role must be able to delete from all registered copy tables.
    /// Originals, permissions, schedules and work receipts have no such link.
    pub async fn protect_copies(&self, db: &mut Client) -> Result<()> {
        let tx = db.transaction().await?;
        postgres::configure(&tx).await?;
        tx.batch_execute(&format!(
            "LOCK TABLE {} IN ACCESS EXCLUSIVE MODE NOWAIT",
            self.names()
        ))
        .await?;
        self.install_copy_guards(&tx).await?;
        for t in self.tables.iter().rev().filter(|t| t.follows_source()) {
            let name = &t.name;
            tx.batch_execute(&format!(
                "DELETE FROM {name} t USING psyche_seat.sources s
                 WHERE t.seat=s.seat AND t.source=s.id AND s.fallen IS NOT NULL"
            ))
            .await?;
        }
        self.check_sources(&tx, true).await?;
        tx.commit().await?;
        Ok(())
    }

    // Recovery already removed withdrawn rows and verified every survivor.
    // Install the triggers under the same table locks, without another DELETE.
    pub(super) async fn install_copy_guards(&self, tx: &Transaction<'_>) -> Result<()> {
        // Hold the original through insertion. A delayed producer either
        // finishes before deletion or sees the tombstone and cannot publish.
        tx.batch_execute(
            "CREATE OR REPLACE FUNCTION psyche_seat.require_live_source() RETURNS trigger
             LANGUAGE plpgsql SET search_path=pg_catalog SET row_security=off AS $$
             BEGIN
                 PERFORM 1 FROM psyche_seat.sources
                 WHERE seat=NEW.seat AND id=NEW.source AND fallen IS NULL FOR SHARE;
                 IF NOT FOUND THEN RAISE EXCEPTION 'copy source unavailable'; END IF;
                 RETURN NULL;
             END; $$",
        )
        .await?;
        let mut delete = String::new();
        let mut check = String::new();
        // Registered products already have their own source and erasure
        // triggers. Their restricted writers cannot read the seat directly.
        for t in self
            .tables
            .iter()
            .rev()
            .filter(|t| t.follows_source() && !t.registered)
        {
            let name = &t.name;
            tx.batch_execute(&format!(
                "CREATE OR REPLACE TRIGGER require_live_source AFTER INSERT OR UPDATE ON {name}
                 FOR EACH ROW EXECUTE FUNCTION psyche_seat.require_live_source()"
            ))
            .await?;
            delete.push_str(&format!(
                "DELETE FROM {name} WHERE seat=NEW.seat AND source=NEW.id;\n"
            ));
            check.push_str(&format!(
                "IF EXISTS (SELECT FROM {name} WHERE seat=NEW.seat AND source=NEW.id)
                 THEN RAISE EXCEPTION 'withdrawn copy remains'; END IF;\n"
            ));
        }
        tx.batch_execute(&format!(
            "CREATE OR REPLACE FUNCTION psyche_seat.erase_product_copies() RETURNS trigger
             LANGUAGE plpgsql SET search_path=pg_catalog SET row_security=off AS $$
             BEGIN
                 {delete}
                 {check}
                 RETURN NULL;
             END; $$;
             CREATE OR REPLACE TRIGGER erase_product_copies AFTER UPDATE OF fallen ON psyche_seat.sources
             FOR EACH ROW WHEN (OLD.fallen IS NULL AND NEW.fallen IS NOT NULL)
             EXECUTE FUNCTION psyche_seat.erase_product_copies()"
        )).await?;
        Ok(())
    }
}
