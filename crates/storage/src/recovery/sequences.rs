// SPDX-License-Identifier: AGPL-3.0-only
use super::{Error, Result, Table};
use tokio_postgres::Transaction;

impl Table {
    // Resolve names exclusively from this database's catalog, in the same
    // column order sealed by Table::schema. Never execute an archive identifier.
    async fn sequences(&self, tx: &Transaction<'_>) -> Result<Vec<String>> {
        let rows = tx
            .query(
                "SELECT q.seqrelid::regclass::text FROM pg_attribute a JOIN pg_sequence q
             ON q.seqrelid=pg_get_serial_sequence($1::text,a.attname)::regclass
             WHERE a.attrelid=$1::text::regclass AND a.attnum>0 AND NOT a.attisdropped
             ORDER BY a.attnum",
                &[&self.name],
            )
            .await?;
        Ok(rows.iter().map(|r| r.get(0)).collect())
    }

    // A deleted or rolled-back insert still consumes an ID. Sequence values
    // are non-MVCC and may include reservations made after the row snapshot.
    pub(super) async fn positions(&self, tx: &Transaction<'_>) -> Result<Vec<(i64, bool)>> {
        let mut positions = Vec::new();
        for name in self.sequences(tx).await? {
            let sql = format!("SELECT last_value,is_called FROM {name}");
            let row = tx.query_one(&*sql, &[]).await?;
            positions.push((row.get(0), row.get(1)));
        }
        Ok(positions)
    }

    pub(super) async fn restart_sequences(
        &self,
        tx: &Transaction<'_>,
        positions: &[(i64, bool)],
    ) -> Result<()> {
        let names = self.sequences(tx).await?;
        if names.len() != positions.len() {
            return Err(Error::Mismatch(self.name.clone()));
        }
        for (name, &(last, called)) in names.iter().zip(positions) {
            // RESTART first gives the transaction a fresh sequence file. This
            // makes rollback discard even a subsequent setval in a rehearsal.
            tx.batch_execute(&format!("ALTER SEQUENCE {name} RESTART WITH {last}"))
                .await?;
            if called {
                tx.query_one("SELECT setval($1::text::regclass,$2,true)", &[name, &last])
                    .await?;
            }
        }
        Ok(())
    }
}
