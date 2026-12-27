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
    fn follows_source(&self) -> bool {
        matches!(
            self.role,
            Some(Role::Conversation | Role::Derived | Role::Files)
        )
    }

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

    pub async fn export(&self, tx: &Transaction<'_>, dest: &Path) -> Result<(Sha256, Sha256)> {
        // Generated values cannot be imported. Seal the complete rows as well
        // so a changed computation cannot silently change an authorization.
        let row=tx.query_one(
            "SELECT string_agg(quote_ident(attname),',' ORDER BY attnum) FILTER (WHERE attgenerated=''),
                    bool_or(attgenerated<>'')
             FROM pg_attribute WHERE attrelid=$1::text::regclass AND attnum>0 AND NOT attisdropped",
            &[&self.name],
        ).await?;
        let columns: &str = row.try_get(0)?;
        let file = File::create_new(self.path(dest)).await?;
        let data = self.copy(tx, columns, "", Some(file)).await?;
        let rows = if row.get::<_, bool>(1) {
            self.copy(tx, "t.*", "", None).await?
        } else {
            data
        };
        Ok((data, rows))
    }

    async fn copy(
        &self,
        tx: &Transaction<'_>,
        columns: &str,
        filter: &str,
        mut file: Option<File>,
    ) -> Result<Sha256> {
        let sql = format!(
            "COPY (SELECT {columns} FROM {} AS t {filter} ORDER BY t::text COLLATE \"C\") TO STDOUT",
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

    // COPY preserves explicit IDs but does not advance owned sequences.
    // RESTART is transactional, including when a rehearsal is rolled back.
    async fn restart_sequences(&self, tx: &Transaction<'_>) -> Result<()> {
        let rows = tx
            .query(
                "SELECT quote_ident(a.attname), q.seqrelid::regclass::text,
                    q.seqincrement, q.seqstart
             FROM pg_attribute a JOIN pg_sequence q ON
                q.seqrelid=pg_get_serial_sequence($1::text,a.attname)::regclass
             WHERE a.attrelid=$1::text::regclass AND a.attnum>0 AND NOT a.attisdropped",
                &[&self.name],
            )
            .await?;
        for row in rows {
            let (column, sequence, step, start): (&str, &str, i64, i64) =
                (row.get(0), row.get(1), row.get(2), row.get(3));
            let aggregate = if step > 0 { "max" } else { "min" };
            let sql = format!("SELECT {aggregate}({column})::bigint FROM {}", self.name);
            let last: Option<i64> = tx.query_one(&*sql, &[]).await?.get(0);
            let next = match last {
                None => start,
                Some(value) => value
                    .checked_add(step)
                    .ok_or_else(|| Error::Mismatch(self.name.clone()))?,
            };
            tx.batch_execute(&format!("ALTER SEQUENCE {sequence} RESTART WITH {next}"))
                .await?;
        }
        Ok(())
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
        live: Option<&Transaction<'_>>,
    ) -> Result<()> {
        for (t, part) in self.0.iter().zip(&manifest.tables) {
            // Before replay every byte must match the archive. After replay
            // derive the expected survivors independently on the frozen source.
            // A target trigger changing another conversation must still fail.
            let expected = if let Some(source) = live.filter(|_| t.follows_source()) {
                let surviving = "WHERE NOT EXISTS (SELECT FROM psyche_seat.sources s
                    WHERE s.seat=t.seat AND s.id=t.source AND s.fallen IS NOT NULL)";
                t.copy(source, "t.*", surviving, None).await?
            } else {
                part.rows
            };
            if t.copy(tx, "t.*", "", None).await? != expected {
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
        guard: &super::ledger::Locked,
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
        for t in &self.0 {
            t.restart_sequences(tx).await?;
        }
        self.compare(tx, manifest, None).await?;
        if self.objects(tx).await? != manifest.objects {
            return Err(Error::Mismatch("object references".into()));
        }
        // Reserve all numbers seen in sealed branches and later withdrawals.
        // A seat absent from the snapshot starts empty above its old cursor.
        for (name, cursor) in &guard.cursors {
            tx.execute(
                "MERGE INTO psyche_seat.seats s USING (VALUES ($1::text,$2::bigint)) f(name,n)
                 ON s.name=f.name
                 WHEN MATCHED AND s.last_record<f.n THEN UPDATE SET last_record=f.n
                 WHEN NOT MATCHED THEN INSERT(name,last_record) VALUES(f.name,f.n)",
                &[name, cursor],
            )
            .await?;
        }
        for (name, source) in &guard.withdrawals {
            let seat: i64 = tx
                .query_one("SELECT id FROM psyche_seat.seats WHERE name=$1", &[name])
                .await?
                .get(0);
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
        let copies = self.0.iter().filter(|t| t.follows_source());
        for t in copies.clone().rev() {
            let name = &t.name;
            tx.execute(
                &*format!(
                    "DELETE FROM {name} t USING psyche_seat.sources s
                WHERE s.seat=t.seat AND s.id=t.source AND s.fallen IS NOT NULL"
                ),
                &[],
            )
            .await?;
        }
        // Product history triggers may write to a table already visited.
        // No writes between this final pass and selecting the surviving blobs.
        check_records(tx).await?;
        for t in copies {
            let name = &t.name;
            let missing = format!(
                "SELECT FROM {name} t WHERE NOT EXISTS
                (SELECT FROM psyche_seat.sources s WHERE s.seat=t.seat
                 AND s.id=t.source AND s.fallen IS NULL) LIMIT 1"
            );
            if tx.query_opt(&*missing, &[]).await?.is_some() {
                return Err(Error::Mismatch(name.clone()));
            }
        }
        Ok(())
    }
}
