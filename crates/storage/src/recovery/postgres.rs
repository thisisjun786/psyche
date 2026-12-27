// SPDX-License-Identifier: MIT
use super::{Error, Plan, Result, Role, Sha256, Table, digest};
use futures_util::{SinkExt, TryStreamExt};
use std::{io::Cursor, path::Path};
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncWriteExt},
};
use tokio_postgres::Transaction;

pub(super) async fn configure(tx: &Transaction<'_>) -> Result<()> {
    tx.batch_execute("SET LOCAL search_path=pg_catalog; SET LOCAL row_security=off;
        SET LOCAL DateStyle='ISO, YMD'; SET LOCAL TimeZone='UTC'; SET LOCAL IntervalStyle='postgres';
        SET LOCAL extra_float_digits=3; SET LOCAL bytea_output='hex'; SET LOCAL synchronous_commit=on").await?;
    let versions: Vec<i32> = tx
        .query_one(
            "SELECT array_agg(version ORDER BY version) FROM psyche_seat.migrations",
            &[],
        )
        .await?
        .try_get(0)?;
    if versions != [1, 2, 3, 4, 5] {
        return Err(Error::Mismatch("seat migrations".into()));
    }
    Ok(())
}

pub(super) async fn check_records(tx: &Transaction<'_>) -> Result<()> {
    let inconsistent = tx
        .query_one(include_str!("integrity.sql"), &[])
        .await?
        .get::<_, bool>(0);
    if inconsistent {
        return Err(Error::Mismatch("seat provenance or erasure".into()));
    }
    Ok(())
}

impl Table {
    pub fn path(&self, set: &Path) -> std::path::PathBuf {
        set.join(format!("{}.copy", self.name))
    }

    // Commit the column contract as well as the data. An empty or reordered
    // table must not silently load into an incompatible schema.
    pub async fn schema(&self, tx: &Transaction<'_>) -> Result<Sha256> {
        let sql = "SELECT json_agg(ARRAY[attname::text,format_type(atttypid,atttypmod),
                   attgenerated::text,attidentity::text] ORDER BY attnum)::text
                   FROM pg_attribute WHERE attrelid=$1::text::regclass AND attnum>0 AND NOT attisdropped";
        let shape: String = tx.query_one(sql, &[&self.name]).await?.try_get(0)?;
        Ok(digest(shape.as_bytes()))
    }

    pub async fn export(&self, tx: &Transaction<'_>, dest: Option<&Path>) -> Result<Sha256> {
        let mut file = match dest {
            Some(dir) => Some(File::create_new(self.path(dir)).await?),
            None => None,
        };
        let sql = format!(
            "COPY (SELECT t.* FROM {} AS t ORDER BY t::text COLLATE \"C\") TO STDOUT",
            self.name
        );
        let rows = tx.copy_out(&*sql).await?;
        tokio::pin!(rows);
        use sha2::Digest;
        let mut hash = sha2::Sha256::new();
        while let Some(row) = rows.try_next().await? {
            hash.update(&row);
            if let Some(f) = &mut file {
                f.write_all(&row).await?
            }
        }
        if let Some(mut f) = file {
            f.flush().await?;
            f.sync_all().await?;
        }
        Ok(Sha256(hash.finalize().into()))
    }

    async fn import(&self, tx: &Transaction<'_>, set: &Path) -> Result<()> {
        let mut file = File::open(self.path(set)).await?;
        let sink = tx
            .copy_in(&*format!("COPY {} FROM STDIN", self.name))
            .await?;
        tokio::pin!(sink);
        loop {
            let mut buf = vec![0; 64 * 1024];
            let n = file.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            buf.truncate(n);
            sink.as_mut().send(Cursor::new(buf)).await?;
        }
        sink.as_mut().finish().await?;
        Ok(())
    }
}

impl Plan {
    pub(super) fn names(&self) -> String {
        self.0
            .iter()
            .map(|t| t.name.as_str())
            .collect::<Vec<_>>()
            .join(",")
    }

    pub(super) async fn compare(
        &self,
        tx: &Transaction<'_>,
        manifest: &super::archive::Manifest,
    ) -> Result<()> {
        for (t, part) in self.0.iter().zip(&manifest.tables) {
            if t.export(tx, None).await? != part.data {
                return Err(Error::Mismatch(t.name.clone()));
            }
        }
        Ok(())
    }

    pub(super) async fn load(
        &self,
        tx: &Transaction<'_>,
        set: &Path,
        manifest: &super::archive::Manifest,
        withdrawals: &[(String, String)],
    ) -> Result<()> {
        configure(tx).await?;
        tx.batch_execute(&format!(
            "LOCK TABLE {} IN ACCESS EXCLUSIVE MODE NOWAIT",
            self.names()
        ))
        .await?;
        for (t, part) in self.0.iter().zip(&manifest.tables) {
            if t.schema(tx).await? != part.schema {
                return Err(Error::Mismatch(t.name.clone()));
            }
            if tx
                .query_opt(&*format!("SELECT FROM {} LIMIT 1", t.name), &[])
                .await?
                .is_some()
            {
                return Err(Error::Occupied);
            }
        }
        for t in &self.0 {
            t.import(tx, set).await?;
        }
        tx.batch_execute("SET CONSTRAINTS ALL IMMEDIATE").await?;
        self.compare(tx, manifest).await?;
        if self.objects(tx).await? != manifest.objects {
            return Err(Error::Mismatch("object references".into()));
        }
        for (name, source) in withdrawals {
            let Some(row) = tx
                .query_opt("SELECT id FROM psyche_seat.seats WHERE name=$1", &[name])
                .await?
            else {
                continue;
            };
            let seat: i64 = row.get(0);
            if !source.starts_with("record:") {
                tx.execute(
                    "INSERT INTO psyche_seat.sources(seat,id,revision)
                     SELECT $1::bigint,$2::text,0 WHERE NOT EXISTS
                     (SELECT FROM psyche_seat.sources WHERE seat=$1 AND id=$2)",
                    &[&seat, source],
                )
                .await?;
            }
            // Exactly the seat's cycle-safe made_from walk and body-erasure trigger.
            tx.execute(
                include_str!("../../../seat-pg/src/withdraw.sql"),
                &[&seat, source],
            )
            .await?;
        }
        check_records(tx).await?;
        for t in self.0.iter().rev().filter(|t| {
            matches!(
                t.role,
                Some(Role::Conversation | Role::Derived | Role::Files)
            )
        }) {
            let name = &t.name;
            tx.execute(
                &*format!(
                    "DELETE FROM {name} t USING psyche_seat.sources s
                WHERE s.seat=t.seat AND s.id=t.source AND s.fallen IS NOT NULL"
                ),
                &[],
            )
            .await?;
            let missing = format!(
                "SELECT FROM {name} t WHERE NOT EXISTS
                (SELECT FROM psyche_seat.sources s WHERE s.seat=t.seat
                 AND s.id=t.source AND s.fallen IS NULL) LIMIT 1"
            );
            if tx.query_opt(&*missing, &[]).await?.is_some() {
                return Err(Error::Mismatch(name.clone()));
            }
        }
        let next: i64 = tx
            .query_one("SELECT coalesce(max(id),0)+1 FROM psyche_seat.seats", &[])
            .await?
            .get(0);
        tx.batch_execute(&format!(
            "ALTER TABLE psyche_seat.seats ALTER COLUMN id RESTART WITH {next}"
        ))
        .await?;
        Ok(())
    }
}
