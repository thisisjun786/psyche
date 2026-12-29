// SPDX-License-Identifier: AGPL-3.0-only
//! Compare the exact multiset of trusted permission and schedule rows.
//! The receipt binds table roles to the restore, even if settings later change.
use super::{Error, Ledger, Plan, Result, Role, digest, postgres, publication};
use std::collections::BTreeMap;
use tokio_postgres::{Client, Transaction};

impl Plan {
    fn review_tables(&self) -> impl Iterator<Item = &super::Table> {
        self.tables
            .iter()
            .filter(|t| matches!(t.role, Some(Role::Schedule | Role::Permission)))
    }

    pub(super) fn review_roles(&self) -> String {
        self.review_tables()
            .map(|t| format!("{} {:?}\n", t.name, t.role.unwrap()))
            .collect()
    }

    async fn read_settings(
        &self,
        tx: &Transaction<'_>,
        log: &Ledger,
    ) -> Result<BTreeMap<String, i64>> {
        postgres::configure(tx).await?;
        let mut rows = BTreeMap::new();
        for t in self.review_tables() {
            tx.batch_execute(&format!("LOCK TABLE {} IN SHARE MODE NOWAIT", t.name))
                .await?;
        }
        if tx
            .query_opt(
                "SELECT FROM psyche_seat.recovery WHERE ledger=$1",
                &[&log.id()],
            )
            .await?
            .is_none()
        {
            return Err(Error::Ledger);
        }
        for t in self.review_tables() {
            // Preserve the distinction between SQL NULL and a JSON value
            // containing null. A whole-row to_jsonb conversion loses it.
            let fields: String = tx.query_one(
                "SELECT string_agg(format('%L,r.%I::text',attname,attname),',' ORDER BY attnum)
                 FROM pg_attribute WHERE attrelid=$1::text::regclass AND attnum>0 AND NOT attisdropped",
                &[&t.name],
            ).await?.try_get(0)?;
            let sql = format!(
                "SELECT json_object(ARRAY[{fields}])::text COLLATE \"C\",count(*) FROM {} r GROUP BY 1",
                t.name
            );
            for row in tx.query(&*sql, &[]).await? {
                rows.insert(
                    format!("{:?} {} {}", t.role.unwrap(), t.name, row.get::<_, &str>(0)),
                    row.get(1),
                );
            }
        }
        Ok(rows)
    }

    /// An absent source means that the original machine was lost. In that
    /// case show every restored row and explicitly label the missing baseline.
    pub async fn review(
        &self,
        target: &mut Client,
        source: Option<&mut Client>,
        log: &Ledger,
        confirm: Option<&str>,
    ) -> Result<String> {
        let mut guard = log.lock()?;
        let review = guard.review.ok_or(Error::ReviewRequired)?;
        let restored = target.transaction().await?;
        if !publication::committed(&restored, review).await? {
            return Err(Error::ReviewRequired);
        }
        let receipt = restored
            .query_one(
                "SELECT roles,folder,ready FROM psyche_seat.restore_receipt WHERE review=$1",
                &[&review.0],
            )
            .await?;
        if !receipt.get::<_, bool>(2) {
            return Err(Error::ReviewRequired);
        }
        if receipt.get::<_, &str>(0) != self.review_roles() {
            return Err(Error::Registration);
        }
        #[cfg(unix)]
        {
            use std::{ffi::OsStr, os::unix::ffi::OsStrExt, path::Path};
            let path = Path::new(OsStr::from_bytes(receipt.get(1)));
            if path.join(publication::PENDING).try_exists()? {
                return Err(Error::ReviewRequired);
            }
        }
        let live = match source {
            Some(db) => Some(db.transaction().await?),
            None => None,
        };
        let mut before = BTreeMap::new();
        let mut text = if let Some(tx) = &live {
            if publication::committed(tx, review).await? {
                return Err(Error::Mismatch(
                    "choose the original database for comparison".into(),
                ));
            }
            before = self.read_settings(tx, log).await?;
            String::from("- current only, + restored only\n")
        } else {
            String::from(
                "Original database unavailable. Showing every restored permission and schedule.\n",
            )
        };
        let after = self.read_settings(&restored, log).await?;
        let token =
            digest(format!("{}\n{text}{before:?}\n{after:?}", review.0).as_bytes()).to_string();
        if let Some(provided) = confirm {
            if provided != token {
                return Err(Error::ReviewRequired);
            }
            // Both sets of table locks and the ledger lock are still held.
            guard.confirm(review)?;
            return Ok("Review confirmed. Delivery may resume.".into());
        }
        let mut changes = before;
        for (row, count) in after {
            *changes.entry(row).or_default() -= count;
        }
        changes.retain(|_, n| *n != 0);
        if changes.is_empty() {
            text.push_str("No permission or schedule changes.\n");
        }
        for (row, count) in changes {
            text.push_str(&format!(
                "{} {}x {row}\n",
                if count > 0 { '-' } else { '+' },
                count.abs()
            ));
        }
        Ok(format!(
            "{text}To enable delivery, run psyche restore confirm {token}"
        ))
    }
}
