// SPDX-License-Identifier: AGPL-3.0-only
use super::{Error, Plan, Result, Role, Sha256, Table, digest};
use futures_util::{SinkExt, TryStreamExt};
use std::{io::Cursor, path::Path};
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncWriteExt},
};
use tokio_postgres::{Transaction, error::SqlState};

/// Stores whose programs have to settle what the backup left open.
pub(crate) const RESTORED: &str = "psyche_backend.restored";

pub(super) async fn configure(tx: &Transaction<'_>) -> Result<()> {
    tx.batch_execute("SET LOCAL search_path=pg_catalog; SET LOCAL row_security=off;
        SET LOCAL DateStyle='ISO, YMD'; SET LOCAL TimeZone='UTC'; SET LOCAL IntervalStyle='postgres';
        SET LOCAL extra_float_digits=3; SET LOCAL bytea_output='hex'; SET LOCAL synchronous_commit=on").await?;
    let versions: Vec<i32> = tx
        .query_one(
            "SELECT ARRAY(SELECT version FROM psyche_seat.migrations ORDER BY version)",
            &[],
        )
        .await?
        .try_get(0)?;
    let supported = crate::schema::versions();
    if versions != supported {
        return Err(Error::Mismatch(format!(
            "unsupported seat schema {versions:?}, expected {supported:?}"
        )));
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
    pub(super) fn follows_source(&self) -> bool {
        // Its rows name holders, and a withdrawal leaves them to the holder.
        self.name != super::FILES
            && matches!(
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
                   attgenerated::text,attidentity::text,seqtypid::regtype::text,seqstart::text,
                   seqincrement::text,seqmax::text,seqmin::text,seqcache::text,seqcycle::text] ORDER BY attnum)::text
                   FROM pg_attribute a LEFT JOIN pg_sequence q ON
                   q.seqrelid=pg_get_serial_sequence($1::text,a.attname)::regclass
                   WHERE attrelid=$1::text::regclass AND attnum>0 AND NOT attisdropped";
        let shape: String = tx.query_one(sql, &[&self.name]).await?.try_get(0)?;
        if self.registered {
            let (schema, table) = self.name.split_once('.').ok_or(Error::Registration)?;
            let history: String = tx
                .query_opt(include_str!("product_guard.sql"), &[&schema, &table])
                .await?
                .ok_or_else(|| Error::Mismatch(self.name.clone()))?
                .try_get(0)?;
            return Ok(digest(format!("{history}\n{shape}").as_bytes()));
        }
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

    pub(super) async fn copy(
        &self,
        tx: &Transaction<'_>,
        columns: &str,
        filter: &str,
        file: Option<File>,
    ) -> Result<Sha256> {
        if super::SESSIONS.contains(&self.name.as_str()) {
            see_every_session(tx, true).await?;
            let hash = self.copy_out(tx, columns, filter, file).await?;
            see_every_session(tx, false).await?;
            return Ok(hash);
        }
        if !super::BACKEND.contains(&self.name.as_str()) {
            return self.copy_out(tx, columns, filter, file).await;
        }
        see_every_store(tx, true).await?;
        let hash = self.copy_out(tx, columns, filter, file).await?;
        see_every_store(tx, false).await?;
        Ok(hash)
    }

    async fn copy_out(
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

/// Every table, and standalone sequence, in the schemas named or in all the others.
/// COPY reads descendants with the parent. Registering both would duplicate their
/// rows and invalidate the only fallback, so these are not plain.
async fn tables(
    db: &Transaction<'_>,
    schemas: &[&str],
    within: bool,
) -> Result<Vec<(String, bool)>> {
    let sql = "SELECT n.nspname||'.'||c.relname,
             c.relkind='r' AND NOT EXISTS (
                SELECT FROM pg_catalog.pg_inherits i
                WHERE i.inhrelid=c.oid OR i.inhparent=c.oid)
         FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid=c.relnamespace
         WHERE (c.relkind IN ('r','p','f') OR (c.relkind='S' AND NOT EXISTS (
             SELECT FROM pg_catalog.pg_depend d WHERE d.classid='pg_class'::regclass
             AND d.objid=c.oid AND d.refclassid='pg_class'::regclass
             AND d.refobjsubid>0 AND d.deptype IN ('a','i'))))
         AND n.nspname !~ '^pg_'
         AND n.nspname NOT IN ('information_schema', 'psyche_fleet')
         AND (n.nspname = ANY($1::text[])) = $2
         ORDER BY 1";
    let rows = db.query(sql, &[&schemas, &within]).await?;
    let each = |row: &tokio_postgres::Row| Ok((row.try_get(0)?, row.try_get(1)?));
    rows.iter().map(each).collect()
}

fn odd(name: &str) -> Error {
    Error::Mismatch(format!(
        "partitioned, inherited or foreign table or standalone sequence {name}"
    ))
}

/// A later version can keep something in these stores that this one would leave out
/// of a backup. So every table there, and every version, has to be a known one.
/// A store that lacks a table would look like one that was never installed, and
/// take the rows of its other tables with it.
pub(super) async fn check_known(db: &Transaction<'_>) -> Result<()> {
    for store in crate::schema::STORES {
        let schema = store.schema;
        let known = [store.tables, store.local].concat();
        let found = tables(db, &[schema], true).await?;
        for (name, plain) in &found {
            if !known.contains(&name.as_str()) {
                return Err(Error::Mismatch(format!("unregistered table {name}")));
            }
            if !plain {
                return Err(odd(name));
            }
        }
        if found.is_empty() {
            continue;
        }
        let there = |table: &&str| found.iter().any(|(name, _)| name == table);
        let history = format!("{schema}.migrations");
        let mut newest = store.versions();
        if there(&history.as_str()) {
            let sql = format!("SELECT coalesce(max(version),0) FROM {history}");
            let version: i32 = db.query_one(&*sql, &[]).await?.try_get(0)?;
            newest = usize::try_from(version).unwrap_or_default();
        }
        if newest > store.versions() {
            return Err(Error::Mismatch(format!(
                "{schema} is newer than this version"
            )));
        }
        let missing = known.iter().find(|table| !there(table));
        if let Some(missing) = missing
            && newest == store.versions()
        {
            return Err(Error::Mismatch(format!("missing table {missing}")));
        }
        if missing.is_some() {
            check_whole(db, &known).await?;
        }
    }
    Ok(())
}

struct Survivors {
    rows: Sha256,
    sequences: Vec<(i64, bool)>,
}

impl Plan {
    /// A managed backup must cover the dedicated product database. A folder
    /// journal cannot be reconstructed from its PostgreSQL binding alone.
    pub async fn check_registration(&self, db: &mut tokio_postgres::Client) -> Result<()> {
        let capture = self.capture_sessions(db, false).await?;
        let (tx, plan) = self.snapshot(db, false).await?;
        plan.check_inventory(&tx).await?;
        plan.check_binding(&tx, capture.bytes()).await?;
        tx.commit().await?;
        Ok(())
    }

    pub(super) async fn check_inventory(&self, db: &Transaction<'_>) -> Result<()> {
        let listed = self.tables.iter().map(|t| t.name.as_str());
        let mut expected: std::collections::BTreeSet<_> = listed
            .filter(|name| !super::optional(name) && !super::FORGE.contains(name))
            .collect();
        // The host reapplies migrations and binds local logins on the target.
        // Registered product data itself must be present in the sealed plan.
        expected.extend([
            super::MEMORIES,
            "psyche_seat.migrations",
            "psyche_product.history",
            "psyche_product.access",
        ]);
        // Every engine can rebuild its projection from the seat and the journal.
        // A restored lease would hand out fencing numbers for a second time, so
        // the hub starts empty and its machines join again. `check_known` looks at the
        // stores that `registered` adds itself when they hold anything.
        check_known(db).await?;
        let stores = crate::schema::STORES.iter().map(|store| store.schema);
        let elsewhere: Vec<_> = crate::schema::derived().into_iter().chain(stores).collect();
        for (name, plain) in tables(db, &elsewhere, false).await? {
            let name = name.as_str();
            if !plain {
                return Err(odd(name));
            }
            // Only once the Git server was opened.
            let optional = self.forge.is_some() && super::FORGE.contains(&name);
            if !expected.remove(name) && !super::DISPOSABLE.contains(&name) && !optional {
                return Err(Error::Mismatch(format!("unregistered table {name}")));
            }
        }
        if let Some(name) = expected.first() {
            return Err(Error::Mismatch(format!("missing table {name}")));
        }
        if self.sessions.is_none()
            && db
                .query_opt("SELECT FROM psyche_seat.journals LIMIT 1", &[])
                .await?
                .is_some()
        {
            return Err(Error::Mismatch(
                "file-backed conversation journals need a separate recovery path".into(),
            ));
        }
        Ok(())
    }

    pub(super) fn names(&self) -> String {
        self.tables
            .iter()
            .map(|t| t.name.as_str())
            .collect::<Vec<_>>()
            .join(",")
    }

    // Determine all expected rows before any product DELETE can fire. A
    // rehearsal uses the independent, frozen source. An ordinary restore has
    // already checked the imported rows and applied the seat withdrawal walk.
    async fn survivors(
        &self,
        tx: &Transaction<'_>,
        manifest: &super::archive::Manifest,
        live: Option<&Transaction<'_>>,
    ) -> Result<Vec<Survivors>> {
        let mut expected = Vec::with_capacity(self.tables.len());
        for (t, part) in self.tables.iter().zip(&manifest.tables) {
            let hash = if t.follows_source() {
                if live.is_none() && t.copy(tx, "t.*", "", None).await? != part.rows {
                    return Err(Error::Mismatch(t.name.clone()));
                }
                let surviving = "WHERE NOT EXISTS (SELECT FROM psyche_seat.sources s
                    WHERE s.seat=t.seat AND s.id=t.source AND s.fallen IS NOT NULL)";
                t.copy(live.unwrap_or(tx), "t.*", surviving, None).await?
            } else if live.is_none()
                && matches!(
                    t.name.as_str(),
                    "psyche_seat.seats"
                        | "psyche_seat.sources"
                        | "psyche_seat.records"
                        | super::MEMORIES
                        | "psyche_backend.rows"
                        | "psyche_files.objects"
                        | "psyche_browser.links"
                        | "psyche_capture.originals"
                )
            {
                // Only the seat cursor, tombstones, erased record or memory bodies and
                // records that follow a withdrawn source may
                // differ from the archive. Freeze their post-replay values too.
                t.copy(tx, "t.*", "", None).await?
            } else {
                part.rows
            };
            // Replay can create empty seats for journals first seen after
            // the snapshot. No product allocator should move during cleanup.
            let sequences = if live.is_none() && t.name == "psyche_seat.seats" {
                t.positions(tx).await?
            } else {
                part.sequences.clone()
            };
            expected.push(Survivors {
                rows: hash,
                sequences,
            });
        }
        Ok(expected)
    }

    pub(super) async fn lock_tables(&self, tx: &Transaction<'_>, mode: &str) -> Result<()> {
        // Exclude registration before the snapshot fixes the table list.
        tx.batch_execute(&format!(
            "LOCK TABLE psyche_product.history IN SHARE MODE NOWAIT;
             LOCK TABLE {}, {} IN {mode} MODE NOWAIT",
            super::MEMORIES,
            self.names()
        ))
        .await?;
        Ok(())
    }

    pub(super) async fn restore_target(
        &self,
        tx: &Transaction<'_>,
        manifest: &super::archive::Manifest,
    ) -> Result<Self> {
        // An offline target may predate the registry or even the recovery table.
        // Report the unsupported version before touching either relation.
        configure(tx).await?;
        self.lock_tables(tx, "ACCESS EXCLUSIVE").await?;
        for store in crate::schema::STORES {
            // A text-only capture has no picture holder in the archive.
            if manifest.has_any(store.tables)
                || (store.schema == crate::schema::FILES.schema
                    && manifest.has_any(crate::schema::BROWSER.tables))
            {
                store.install(tx).await.map_err(refused)?;
            }
        }
        if manifest.has_any(&super::FORGE) {
            crate::forge::install(tx).await?;
        }
        self.registered(tx, "ACCESS EXCLUSIVE", Some(manifest))
            .await
    }

    pub(super) async fn registered(
        &self,
        tx: &Transaction<'_>,
        mode: &str,
        manifest: Option<&super::archive::Manifest>,
    ) -> Result<Self> {
        let mut plan = self.clone();
        let sql = r#"SELECT namespace, created_table FROM psyche_product.history
                     WHERE created_table IS NOT NULL
                     ORDER BY namespace COLLATE "C", created_table COLLATE "C""#;
        for row in tx.query(sql, &[]).await? {
            let name = format!("{}.{}", row.get::<_, &str>(0), row.get::<_, &str>(1));
            if !crate::products::relation(&name) || self.tables.iter().any(|t| t.name == name) {
                return Err(Error::Registration);
            }
            tx.batch_execute(&format!("LOCK TABLE {name} IN {mode} MODE NOWAIT"))
                .await?;
            plan.tables.push(Table {
                name,
                role: Some(Role::Derived),
                registered: true,
            });
        }
        // Empty memory stores preserve the exact pre-007 v2 inventory. A
        // sealed archive can only add this one fixed, installation-owned table.
        let populated = has_memories(tx).await?;
        if manifest.is_some() && populated {
            return Err(Error::Occupied);
        }
        if populated || manifest.is_some_and(|m| m.tables.iter().any(|t| t.name == super::MEMORIES))
        {
            plan.tables.push(Table {
                name: super::MEMORIES.to_owned(),
                role: None,
                registered: false,
            });
        }
        let populated = has_backend_rows(tx).await?;
        if manifest.is_some() && populated {
            return Err(Error::Occupied);
        }
        if populated || manifest.is_some_and(|m| m.has_any(super::BACKEND)) {
            tx.batch_execute(&format!(
                "LOCK TABLE {} IN {mode} MODE NOWAIT",
                super::BACKEND.join(",")
            ))
            .await?;
            plan.tables.extend(super::BACKEND.iter().map(|name| Table {
                name: (*name).to_owned(),
                role: None,
                registered: false,
            }));
        }
        let populated = self.forge.is_some()
            && has_forge_tables(tx).await?
            && tx
                .query_opt("SELECT FROM psyche_forge.areas LIMIT 1", &[])
                .await?
                .is_some();
        if manifest.is_some() && populated {
            return Err(Error::Occupied);
        }
        if populated || manifest.is_some_and(|m| m.has_any(&super::FORGE)) {
            let names = super::FORGE.join(",");
            tx.batch_execute(&format!("LOCK TABLE {names} IN {mode} MODE NOWAIT"))
                .await?;
            plan.tables.extend(super::FORGE.map(|name| Table {
                name: name.to_owned(),
                role: None,
                registered: false,
            }));
        }
        for store in crate::schema::optional() {
            // Hold writers out of empty tables too. They would fill them during an
            // upgrade, after the backup left them out.
            let populated =
                lock_found(tx, store.tables, mode).await? && has_rows(tx, store.tables).await?;
            if manifest.is_some() && populated {
                return Err(Error::Occupied);
            }
            // A pending withdrawal can still name a picture after its page is gone.
            // Preserve the arrival sequence even if it was the last original.
            let keep_cursor = manifest.is_none()
                && store.schema == crate::schema::CAPTURE.schema
                && has_tables(tx, crate::schema::BROWSER.tables).await?
                && has_rows(tx, crate::schema::BROWSER.tables).await?;
            if populated || keep_cursor || manifest.is_some_and(|m| m.has_any(store.tables)) {
                plan.tables.extend(store.tables.iter().map(|name| Table {
                    name: (*name).to_owned(),
                    role: store.role,
                    registered: false,
                }));
            }
        }
        Ok(plan)
    }

    pub(super) async fn load(
        &self,
        tx: &Transaction<'_>,
        set: &Path,
        manifest: &super::archive::Manifest,
        guard: &super::ledger::Locked,
        live: Option<&Transaction<'_>>,
    ) -> Result<()> {
        if self
            .tables
            .iter()
            .map(|t| &t.name)
            .ne(manifest.tables.iter().map(|p| &p.name))
        {
            return Err(Error::Registration);
        }
        if self.set_id.is_some() {
            self.check_inventory(tx).await?;
        }
        let backend = self
            .tables
            .iter()
            .any(|t| super::BACKEND.contains(&t.name.as_str()));
        if backend {
            // COPY refuses to fill a table whose policy binds the writer. The
            // owner is free of it until the import is complete.
            guard_backend(tx, false).await?;
        }
        let sessions = self
            .tables
            .iter()
            .any(|t| super::SESSIONS.contains(&t.name.as_str()));
        if sessions {
            guard_sessions(tx, false).await?;
        }
        for (t, part) in self.tables.iter().zip(&manifest.tables) {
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
        if self.set_id.is_some() {
            // A rehearsal clone or an interrupted import can already have our
            // copy guards. Replay must verify the archived rows before deletion.
            // The exclusive locks span removal and reinstallation below.
            tx.batch_execute("DROP TRIGGER IF EXISTS erase_product_copies ON psyche_seat.sources")
                .await?;
            for t in self
                .tables
                .iter()
                .filter(|t| t.follows_source() && !t.registered)
            {
                tx.batch_execute(&format!(
                    "DROP TRIGGER IF EXISTS require_live_source ON {}",
                    t.name
                ))
                .await?;
            }
        }
        // A view of what this database held before must not outlive the import.
        crate::schema::drop_projections(tx).await?;
        for t in &self.tables {
            t.import(tx, set).await?;
        }
        tx.batch_execute("SET CONSTRAINTS ALL IMMEDIATE").await?;
        for (t, part) in self.tables.iter().zip(&manifest.tables) {
            t.restart_sequences(tx, &part.sequences).await?;
            if t.copy(tx, "t.*", "", None).await? != part.rows {
                return Err(Error::Mismatch(t.name.clone()));
            }
        }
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
        tx.batch_execute("SET CONSTRAINTS psyche_seat.erase_product_source DEFERRED")
            .await?;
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
            tx.execute(crate::schema::WITHDRAW, &[&seat, source])
                .await?;
            crate::schema::withdraw_browser(tx, seat, source).await?;
        }
        let expected = self.survivors(tx, manifest, live).await?;
        tx.batch_execute("SET CONSTRAINTS psyche_seat.erase_product_source IMMEDIATE")
            .await?;
        for t in self
            .tables
            .iter()
            .rev()
            .filter(|t| t.follows_source() && !t.registered)
        {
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
        self.rebuild_search(tx).await?;
        // Product history triggers may write to a table already visited.
        // No writes between this final pass and selecting the surviving blobs.
        check_records(tx).await?;
        for (t, surviving) in self.tables.iter().zip(expected) {
            if t.copy(tx, "t.*", "", None).await? != surviving.rows
                || (!surviving.sequences.is_empty()
                    && t.positions(tx).await? != surviving.sequences)
            {
                return Err(Error::Mismatch(t.name.clone()));
            }
        }
        if !self.tables.iter().any(|t| t.name == super::MEMORIES) && has_memories(tx).await? {
            return Err(Error::Mismatch(super::MEMORIES.into()));
        }
        self.check_sources(tx, true).await?;
        if self.set_id.is_some() {
            self.install_copy_guards(tx).await?;
        }
        if backend {
            check_backend_records(tx).await?;
            // What was open in the backup may have been done since.
            tx.batch_execute(&format!(
                "INSERT INTO {RESTORED} SELECT DISTINCT store FROM psyche_backend.rows
                 ON CONFLICT DO NOTHING"
            ))
            .await?;
            guard_backend(tx, true).await?;
        }
        if sessions {
            guard_sessions(tx, true).await?;
        }
        Ok(())
    }

    // Fallen sources can still have old product rows at capture. Replay must
    // remove them. A missing source can never be reconciled with the ledger.
    pub(super) async fn check_sources(&self, tx: &Transaction<'_>, restored: bool) -> Result<()> {
        for t in self.tables.iter().filter(|t| t.follows_source()) {
            let name = &t.name;
            let missing = format!(
                "SELECT FROM {name} t WHERE NOT EXISTS
                (SELECT FROM psyche_seat.sources s WHERE s.seat=t.seat
                 AND s.id=t.source AND (NOT $1 OR s.fallen IS NULL)) LIMIT 1"
            );
            if tx.query_opt(&*missing, &[&restored]).await?.is_some() {
                return Err(Error::Mismatch(name.clone()));
            }
        }
        Ok(())
    }
}

fn refused(error: crate::schema::Error) -> Error {
    match error {
        crate::schema::Error::Database(error) => error.into(),
        error => Error::Mismatch(error.to_string()),
    }
}

pub(super) async fn has_tables(tx: &Transaction<'_>, tables: &[&str]) -> Result<bool> {
    let sql = "SELECT to_regclass($1::text) IS NOT NULL";
    Ok(tx.query_one(sql, &[&tables[0]]).await?.get(0))
}

/// Lock tables that only some databases have. False if this one has none. A query for
/// the tables would already fix what a repeatable read sees, and a writer could
/// then commit before the lock. So this tries the lock itself.
pub(super) async fn lock_found(tx: &Transaction<'_>, tables: &[&str], mode: &str) -> Result<bool> {
    let sql = format!("LOCK TABLE {} IN {mode} MODE NOWAIT", tables.join(","));
    tx.batch_execute("SAVEPOINT found").await?;
    let locked = match tx.batch_execute(&sql).await {
        Ok(()) => true,
        Err(error)
            if matches!(
                error.code(),
                Some(&SqlState::UNDEFINED_TABLE | &SqlState::INVALID_SCHEMA_NAME)
            ) =>
        {
            tx.batch_execute("ROLLBACK TO found").await?;
            false
        }
        Err(error) => return Err(error.into()),
    };
    tx.batch_execute("RELEASE found").await?;
    Ok(locked)
}

/// Nobody installs this store until this transaction ends.
pub(super) async fn keep_out(tx: &Transaction<'_>, store: &crate::schema::Store) -> Result<()> {
    tx.batch_execute(store.lock).await?;
    if has_tables(tx, store.tables).await? {
        // Someone did, just before. This transaction cannot see their rows.
        return Err(Error::Busy);
    }
    Ok(())
}

/// Whether all of these tables are there. An update can bring more of them. Until
/// then the older ones must be empty, because a backup cannot name them alone.
async fn check_whole(tx: &Transaction<'_>, tables: &[&str]) -> Result<bool> {
    let sql = "SELECT name FROM unnest($1::text[]) name WHERE to_regclass(name) IS NOT NULL";
    let rows = tx.query(sql, &[&tables]).await?;
    let there: Vec<&str> = rows.iter().map(|row| row.get(0)).collect();
    let data: Vec<_> = there
        .iter()
        .copied()
        .filter(|table| !table.ends_with(".migrations"))
        .collect();
    if there.len() < tables.len() && !data.is_empty() && has_rows(tx, &data).await? {
        let schema = tables[0].split('.').next().unwrap_or_default();
        return Err(Error::Mismatch(format!(
            "{schema} is at an earlier version; open its records once to bring them up to date"
        )));
    }
    Ok(there.len() == tables.len())
}

async fn has_rows(tx: &Transaction<'_>, tables: &[&str]) -> Result<bool> {
    let any: Vec<_> = tables
        .iter()
        .map(|table| format!("EXISTS (SELECT FROM {table})"))
        .collect();
    let sql = format!("SELECT {}", any.join(" OR "));
    let sessions = super::SESSIONS.contains(&tables[0]);
    if sessions {
        see_every_session(tx, true).await?;
    }
    let found = tx.query_one(&*sql, &[]).await?.get(0);
    if sessions {
        see_every_session(tx, false).await?;
    }
    Ok(found)
}

async fn has_memories(tx: &Transaction<'_>) -> Result<bool> {
    Ok(tx
        .query_opt("SELECT FROM psyche_seat.memories LIMIT 1", &[])
        .await?
        .is_some())
}

/// Look past the policies that keep the stores apart. Only the owner of the
/// tables can. For anyone else row security stays off, which makes PostgreSQL
/// refuse the query instead of leaving rows out.
async fn see_every_store(tx: &Transaction<'_>, on: bool) -> Result<()> {
    tx.execute(
        "SELECT set_config('psyche_backend.every_store', CASE WHEN $1 THEN 'on' ELSE '' END, true),
                set_config('row_security', CASE WHEN $1 AND psyche_backend.owns(CURRENT_USER)
                                           THEN 'on' ELSE 'off' END, true)",
        &[&on],
    )
    .await?;
    Ok(())
}

/// The same for the conversations, which have one policy for all.
async fn see_every_session(tx: &Transaction<'_>, on: bool) -> Result<()> {
    tx.execute(
        "SELECT set_config('psyche_session.every_store', CASE WHEN $1 THEN 'on' ELSE '' END, true),
                set_config('row_security', CASE WHEN $1 THEN 'on' ELSE 'off' END, true)",
        &[&on],
    )
    .await?;
    Ok(())
}

/// COPY refuses to fill a table whose policy binds the writer.
async fn guard_sessions(tx: &Transaction<'_>, on: bool) -> Result<()> {
    let force = if on { "FORCE" } else { "NO FORCE" };
    for table in super::SESSIONS {
        let sql = format!("ALTER TABLE {table} {force} ROW LEVEL SECURITY");
        tx.batch_execute(&sql).await?;
    }
    Ok(())
}

/// The policies and the check of a new link, off during an import. The links of
/// withdrawn sources are in a backup to keep their IDs taken, and that check
/// would refuse them. `check_backend_records` looks at the result instead.
async fn guard_backend(tx: &Transaction<'_>, on: bool) -> Result<()> {
    let force = if on { "FORCE" } else { "NO FORCE" };
    for table in super::BACKEND.iter().chain([&RESTORED]) {
        let sql = format!("ALTER TABLE {table} {force} ROW LEVEL SECURITY");
        tx.batch_execute(&sql).await?;
    }
    let enable = if on { "ENABLE" } else { "DISABLE" };
    let sql = format!("ALTER TABLE psyche_backend.links {enable} TRIGGER require_source");
    tx.batch_execute(&sql).await?;
    Ok(())
}

/// Version 2 of the tables brought the links. A database that never opened them
/// since holds the older ones, whose rows a backup cannot name yet.
pub(super) async fn has_backend_tables(tx: &Transaction<'_>) -> Result<bool> {
    check_whole(tx, super::BACKEND).await
}

/// An installation that never opened the Git server since an update has the
/// older tables only.
pub(crate) async fn has_forge_tables(tx: &Transaction<'_>) -> Result<bool> {
    check_whole(tx, &super::FORGE).await
}

async fn has_backend_rows(tx: &Transaction<'_>) -> Result<bool> {
    if !has_backend_tables(tx).await? {
        return Ok(false);
    }
    see_every_store(tx, true).await?;
    let sql = "SELECT EXISTS (SELECT FROM psyche_backend.rows)
                   OR EXISTS (SELECT FROM psyche_backend.links)";
    let found = tx.query_one(sql, &[]).await?.get(0);
    see_every_store(tx, false).await?;
    Ok(found)
}

// A link names a source that the seat knows, and no record outlives its source.
async fn check_backend_records(tx: &Transaction<'_>) -> Result<()> {
    let broken = "SELECT EXISTS (
        SELECT FROM psyche_backend.links l
        LEFT JOIN psyche_seat.sources s ON s.seat=l.seat AND s.id=l.source
        WHERE s.id IS NULL OR (s.fallen IS NOT NULL AND EXISTS (
            SELECT FROM psyche_backend.rows r
            WHERE r.store=l.store AND psyche_backend.subject(r.key)=l.subject)))";
    if tx.query_one(broken, &[]).await?.get(0) {
        return Err(Error::Mismatch("sources of backend records".into()));
    }
    Ok(())
}
