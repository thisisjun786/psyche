// SPDX-License-Identifier: AGPL-3.0-only
//! Who holds which large file. One table in PostgreSQL answers for every holder and for both kinds of store.
//!
//! A file is complete in the store before its row exists. A row that cannot be written leaves only an object that
//! nobody names, and [`Catalog::collect`] removes that later.
use super::{Bucket, LARGEST, LargeFiles, LargeFilesError, Reading, Sha256, StoreError, TakeError};
use futures_util::{Stream, TryStreamExt as _};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{Mutex, MutexGuard};
use tokio_postgres::{Client, Config, NoTls, Transaction};

/// How long an object stays after the last holder let go of it.
pub const IDLE: Duration = Duration::from_secs(7 * 24 * 3600);
/// Recording holds it shared, and removing an object holds it alone, in every process of the installation.
const GATE: &str = "1886615909, 1818649957";

#[derive(Debug, thiserror::Error)]
pub enum CatalogError {
    #[error("invalid browser picture reference")]
    InvalidPicture,
    #[error("no file of this owner has the sha256 {0}")]
    NotHeld(Sha256),
    #[error("a large file holds at most 5 GiB")]
    TooLarge,
    #[error(transparent)]
    Bytes(#[from] StoreError),
    #[error(transparent)]
    Take(#[from] TakeError),
    #[error(transparent)]
    Schema(#[from] crate::schema::Error),
    // The code alone. A message can quote private text.
    #[error("the records of large files{}", .0.code().map_or(String::new(), |c| format!(" ({})", c.code())))]
    Database(#[from] tokio_postgres::Error),
}

impl From<LargeFilesError> for CatalogError {
    fn from(error: LargeFilesError) -> Self {
        StoreError::from(error).into()
    }
}

type Result<T> = std::result::Result<T, CatalogError>;

/// What keeps a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Conversation,
    Mail,
    Capture,
    Desk,
    Run,
    Forge,
}

impl Kind {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Conversation => "conversation",
            Self::Mail => "mail",
            Self::Capture => "capture",
            Self::Desk => "desk",
            Self::Run => "run",
            Self::Forge => "forge",
        }
    }
}

/// One message, capture, run or repository that keeps files, and whose it is. Only the same `owner` can read them.
#[derive(Clone, Copy, Debug)]
pub struct Holder<'a> {
    pub kind: Kind,
    pub owner: &'a str,
    pub id: &'a str,
}

/// What a person knows a file by.
#[derive(Clone, Copy, Debug, Default)]
pub struct About<'a> {
    pub mime: &'a str,
    pub name: &'a str,
}

pub struct Catalog {
    files: Arc<LargeFiles>,
    config: Config,
    db: Mutex<Client>,
}

impl std::fmt::Debug for Catalog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Catalog")
    }
}

async fn connect(config: &Config) -> Result<Client> {
    let (client, driver) = config.connect(NoTls).await?;
    tokio::spawn(driver);
    Ok(client)
}

async fn gate(tx: &Transaction<'_>, alone: bool) -> Result<()> {
    let shared = if alone { "" } else { "_shared" };
    tx.batch_execute(&format!("SELECT pg_advisory_xact_lock{shared}({GATE})"))
        .await?;
    Ok(())
}

fn hash(text: &str) -> Sha256 {
    text.parse().expect("the table takes only a sha256")
}

impl Catalog {
    /// Copy what the store lacks from `former`, where an earlier version kept it. With
    /// `own` nobody else uses `former`, so everything in it moves. Otherwise only
    /// what somebody here holds is copied.
    ///
    /// # Errors
    /// A store or the database does not answer, or an object in `former` is damaged.
    /// That one stays there, and the others are copied all the same.
    pub async fn bring(&self, former: &LargeFiles, own: bool) -> Result<()> {
        let there = former.list(Bucket::Files).await?;
        let there: Vec<_> = there
            .iter()
            .filter_map(|object| Some((object.key.parse::<Sha256>().ok()?, object.size)))
            .collect();
        let names: Vec<_> = there.iter().map(|(sha256, _)| sha256.to_string()).collect();
        if names.is_empty() {
            return Ok(());
        }
        // Nobody removes an object from the store before all of them are in.
        let mut db = connect(&self.config).await?;
        let tx = db.transaction().await?;
        gate(&tx, false).await?;
        let sql = "SELECT DISTINCT sha256 FROM psyche_files.objects
             WHERE bucket='files' AND sha256=ANY($1)";
        let recorded: HashSet<_> = tx
            .query(sql, &[&names])
            .await?
            .iter()
            .map(|row| hash(row.get(0)))
            .collect();
        let coming = there.iter().map(|(sha256, _)| *sha256);
        let _using = self.files.using_all(coming).await;
        let mut damaged = Ok(());
        for (sha256, size) in there {
            if !own && !recorded.contains(&sha256) {
                continue;
            }
            let copied = match self.files.holds(Bucket::Files, &sha256, size).await {
                // Only the size was compared, and the other copy is about to go.
                Ok(true) if own => {
                    let mut nowhere = tokio::io::sink();
                    let read = self
                        .files
                        .read_into(Bucket::Files, &sha256, size, &mut nowhere);
                    read.await
                }
                Ok(true) => Ok(()),
                Ok(false) => former.copy(Bucket::Files, &sha256, size, &self.files).await,
                // One of the two is damaged. Both stay for whoever looks at them.
                Err(LargeFilesError::SizeMismatch) => Err(StoreError::Differs(sha256)),
                Err(error) => Err(error.into()),
            };
            match copied {
                Ok(()) => {}
                // Another program was faster.
                Err(StoreError::Missing(_)) => continue,
                Err(error @ StoreError::Differs(_)) => {
                    damaged = Err(error.into());
                    continue;
                }
                Err(error) => return Err(error.into()),
            }
            if own {
                former.delete(Bucket::Files, &sha256.to_string()).await?;
            }
        }
        tx.commit().await?;
        damaged
    }

    /// Connect to a local database and bring its tables up to this version.
    ///
    /// # Errors
    /// The database does not answer or a newer version made the tables.
    pub async fn open(config: Config, files: Arc<LargeFiles>) -> Result<Self> {
        let mut db = connect(&config).await?;
        let tx = db.transaction().await?;
        crate::schema::install_files(&tx).await?;
        tx.commit().await?;
        Ok(Self {
            files,
            config,
            db: Mutex::new(db),
        })
    }

    #[must_use]
    pub fn files(&self) -> &Arc<LargeFiles> {
        &self.files
    }

    async fn db(&self) -> Result<MutexGuard<'_, Client>> {
        let mut db = self.db.lock().await;
        if db.is_closed() {
            *db = connect(&self.config).await?;
        }
        Ok(db)
    }

    /// Store bytes and record who holds them, in that order.
    ///
    /// # Errors
    /// Nothing is recorded unless the complete file is in the store.
    pub async fn add<B: AsRef<[u8]>, E>(
        &self,
        holder: Holder<'_>,
        about: About<'_>,
        bytes: &mut (impl Stream<Item = std::result::Result<B, E>> + Unpin),
    ) -> Result<(Sha256, u64)> {
        let (sha256, size) = self.files.add(Bucket::Files, bytes).await?;
        self.record(holder, about, &[(sha256, size)]).await?;
        Ok((sha256, size))
    }

    /// Record a holder of objects that are in the store already, such as after an upload to a signed address. All of
    /// them or none.
    ///
    /// # Errors
    /// [`StoreError::Missing`] for an object that is not there, and [`LargeFilesError::SizeMismatch`] for another size.
    pub async fn record(
        &self,
        holder: Holder<'_>,
        about: About<'_>,
        objects: &[(Sha256, u64)],
    ) -> Result<()> {
        let mut db = self.db().await?;
        let tx = db.transaction().await?;
        // A collection in another process waits, and then sees these rows.
        gate(&tx, false).await?;
        for (sha256, size) in objects {
            if *size > LARGEST {
                return Err(CatalogError::TooLarge);
            }
            if !self.files.holds(Bucket::Files, sha256, *size).await? {
                return Err(StoreError::Missing(*sha256).into());
            }
            tx.execute(
                "INSERT INTO psyche_files.objects(bucket,sha256,size,kind,owner,holder,mime,name)
                 VALUES ('files',$1,$2,$3,$4,$5,$6,$7)
                 ON CONFLICT (sha256,bucket,kind,owner,holder) DO UPDATE SET released=NULL",
                &[
                    &sha256.to_string(),
                    &size.cast_signed(),
                    &holder.kind.name(),
                    &holder.owner,
                    &holder.id,
                    &about.mime,
                    &about.name,
                ],
            )
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// The size of a file that this owner holds.
    ///
    /// # Errors
    /// [`CatalogError::NotHeld`] also for a file that only someone else holds.
    pub async fn size(&self, owner: &str, sha256: &Sha256) -> Result<u64> {
        let sql = "SELECT size FROM psyche_files.objects
            WHERE bucket='files' AND sha256=$1 AND owner=$2 AND released IS NULL LIMIT 1";
        let db = self.db().await?;
        let row = db.query_opt(sql, &[&sha256.to_string(), &owner]).await?;
        let size: i64 = row.ok_or(CatalogError::NotHeld(*sha256))?.get(0);
        Ok(size.cast_unsigned())
    }

    /// Read a file that this owner holds. Each piece is at most a part of it, and the last one comes only if the whole
    /// is intact.
    ///
    /// # Errors
    /// [`CatalogError::NotHeld`], or [`StoreError::Missing`] for a file that should be there and is not.
    pub async fn read(&self, owner: &str, sha256: &Sha256) -> Result<Reading> {
        let size = self.size(owner, sha256).await?;
        Ok(self.files.open(Bucket::Files, sha256, size).await?)
    }

    /// Every file that this holder keeps, with its size.
    ///
    /// # Errors
    /// The database does not answer.
    pub async fn held(&self, holder: Holder<'_>) -> Result<HashMap<Sha256, u64>> {
        let sql = "SELECT sha256,size FROM psyche_files.objects WHERE bucket='files'
            AND kind=$1 AND owner=$2 AND holder=$3 AND released IS NULL";
        let db = self.db().await?;
        let kind = holder.kind.name();
        let rows = db.query(sql, &[&kind, &holder.owner, &holder.id]).await?;
        let entry = |row: &tokio_postgres::Row| {
            let size: i64 = row.get(1);
            (hash(row.get(0)), size.cast_unsigned())
        };
        Ok(rows.iter().map(entry).collect())
    }

    /// The ID of everyone of this kind and owner who holds a file.
    ///
    /// # Errors
    /// The database does not answer.
    pub async fn holders(&self, kind: Kind, owner: &str) -> Result<Vec<String>> {
        let sql = "SELECT DISTINCT holder FROM psyche_files.objects
            WHERE bucket='files' AND kind=$1 AND owner=$2 AND released IS NULL";
        let rows = self.db().await?.query(sql, &[&kind.name(), &owner]).await?;
        Ok(rows.iter().map(|row| row.get(0)).collect())
    }

    /// Let go of everything that this holder kept, except `live`.
    ///
    /// # Errors
    /// The database does not answer. Then nothing changed.
    pub async fn keep(&self, holder: Holder<'_>, live: &[Sha256]) -> Result<u64> {
        let live: Vec<_> = live.iter().map(ToString::to_string).collect();
        let db = self.db().await?;
        let sql = "UPDATE psyche_files.objects SET released=now()
            WHERE kind=$1 AND owner=$2 AND holder=$3 AND released IS NULL AND sha256<>ALL($4)";
        let holder: [&(dyn tokio_postgres::types::ToSql + Sync); 4] =
            [&holder.kind.name(), &holder.owner, &holder.id, &live];
        Ok(db.execute(sql, &holder).await?)
    }

    /// Finish explicitly withdrawn browser originals after the journal sweep.
    /// Only the final holder releases the bytes. A failed unlink rolls back the
    /// pending names, and removing an already missing file succeeds on retry.
    ///
    /// # Errors
    /// Fails if the remaining holders cannot be checked or the object cannot be removed.
    pub async fn finish_browser(&self, journal: &str, owner: &str) -> Result<()> {
        let mut db = self.db().await?;
        if !db
            .query_one(
                "SELECT to_regclass('psyche_browser.links') IS NOT NULL",
                &[],
            )
            .await?
            .get::<_, bool>(0)
        {
            return Ok(());
        }
        let tx = db.transaction().await?;
        let sql = "DELETE FROM psyche_browser.links
                   WHERE journal=$1 AND owner=$2 AND withdrawn RETURNING pictures";
        let rows = tx.query(sql, &[&journal, &owner]).await?;
        let mut pending = HashSet::new();
        for row in rows {
            for name in row.try_get::<_, Vec<String>>(0)? {
                let sha = name
                    .parse::<Sha256>()
                    .map_err(|_| CatalogError::InvalidPicture)?;
                pending.insert(sha.to_string());
            }
        }
        if !pending.is_empty() {
            let _pins = self.files.gc_gate.write().await;
            gate(&tx, true).await?;
            // Capture and ingest keep their own references outside the catalog.
            for (table, sql) in crate::schema::STORES
                .iter()
                .filter_map(|store| store.large_files)
            {
                if !tx
                    .query_one("SELECT to_regclass($1) IS NOT NULL", &[&table])
                    .await?
                    .get::<_, bool>(0)
                {
                    continue;
                }
                tx.batch_execute(&format!("LOCK TABLE {table} IN SHARE MODE"))
                    .await?;
                let names: Vec<_> = pending.iter().collect();
                let query = format!(
                    "SELECT sha FROM ({sql}) AS held(bucket,sha,size)
                    WHERE bucket='files' AND sha=ANY($1)"
                );
                for row in tx.query(&query, &[&names]).await? {
                    pending.remove(row.get::<_, &str>(0));
                }
            }
            // Product file tables have the source guard installed by the
            // recovery plan and the same object columns as the catalog.
            let products = "SELECT format('%I.%I', n.nspname, c.relname)
                FROM pg_trigger t JOIN pg_class c ON c.oid=t.tgrelid
                JOIN pg_namespace n ON n.oid=c.relnamespace
                WHERE t.tgfoid=to_regprocedure('psyche_seat.require_live_source()')
                AND (SELECT count(*) FROM pg_attribute a WHERE a.attrelid=c.oid
                     AND a.attname IN ('bucket','sha256','size') AND NOT a.attisdropped)=3";
            for row in tx.query(products, &[]).await? {
                let table: &str = row.get(0);
                tx.batch_execute(&format!("LOCK TABLE {table} IN SHARE MODE"))
                    .await?;
                let names: Vec<_> = pending.iter().collect();
                let sql =
                    format!("SELECT sha256 FROM {table} WHERE bucket='files' AND sha256=ANY($1)");
                for row in tx.query(&sql, &[&names]).await? {
                    pending.remove(row.get::<_, &str>(0));
                }
            }
            for name in pending {
                let held = "SELECT FROM psyche_files.objects
                    WHERE bucket='files' AND sha256=$1 AND released IS NULL LIMIT 1";
                if tx.query_opt(held, &[&name]).await?.is_some() {
                    continue;
                }
                let released = "DELETE FROM psyche_files.objects WHERE bucket='files' AND sha256=$1
                    AND released IS NOT NULL";
                tx.execute(released, &[&name]).await?;
                self.files.delete(Bucket::Files, &name).await?;
            }
        }
        tx.commit().await?;
        Ok(())
    }

    /// Remove objects that nobody has held for [`IDLE`], also those that no row ever named, such as an upload whose
    /// record failed. `held` has to name everything that other tables of the installation point to. Returns the names
    /// of what is gone.
    ///
    /// # Errors
    /// What was removed until then stays removed. The next call goes on.
    pub async fn collect(&self, held: &HashSet<Sha256>) -> Result<Vec<Sha256>> {
        self.files
            .clear_abandoned()
            .await
            .map_err(StoreError::from)?;
        self.files.begin_gc().await;
        let idle = IDLE.as_secs_f64();
        let mut idle_since: HashSet<Sha256> = self
            .db()
            .await?
            .query(
                "SELECT sha256 FROM psyche_files.objects WHERE bucket='files' GROUP BY sha256
                 HAVING bool_and(released IS NOT NULL AND released<now()-make_interval(secs=>$1))",
                &[&idle],
            )
            .await?
            .iter()
            .map(|row| hash(row.get(0)))
            .collect();
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let before = now.unwrap_or_default().saturating_sub(IDLE).as_secs();
        let objects = self.files.list(Bucket::Files).await?.into_iter();
        idle_since.extend(
            objects
                .filter(|object| object.modified < before.cast_signed())
                .filter_map(|object| object.key.parse::<Sha256>().ok()),
        );
        let mut removed = Vec::new();
        for sha256 in idle_since {
            if held.contains(&sha256) {
                continue;
            }
            let name = sha256.to_string();
            let mut db = self.db().await?;
            let tx = db.transaction().await?;
            gate(&tx, true).await?;
            tx.execute(
                "DELETE FROM psyche_files.objects o WHERE bucket='files' AND sha256=$1
                 AND NOT EXISTS (SELECT FROM psyche_files.objects k WHERE k.bucket=o.bucket AND k.sha256=o.sha256
                    AND (k.released IS NULL OR k.released>=now()-make_interval(secs=>$2)))",
                &[&name, &idle],
            )
            .await?;
            // Someone took hold of it since the list was made.
            let sql = "SELECT FROM psyche_files.objects WHERE bucket='files' AND sha256=$1 LIMIT 1";
            let named = tx.query_opt(sql, &[&name]).await?.is_some();
            if named {
                continue;
            }
            // It arrived again since the list was made, and its row is still to come.
            let modified = self.files.modified(Bucket::Files, &sha256).await?;
            if modified.is_some_and(|at| at >= before.cast_signed()) {
                continue;
            }
            if self.files.delete_if_unpinned(Bucket::Files, &name).await? {
                // Ending here instead leaves released rows, which the next call reads again.
                tx.commit().await?;
                removed.push(sha256);
            }
        }
        Ok(removed)
    }
}

/// The pieces of bytes that are in memory already.
pub fn pieces(bytes: Arc<[u8]>) -> impl Stream<Item = std::io::Result<Vec<u8>>> + Send + Unpin {
    let parts = (0..bytes.len()).step_by(super::CHUNK);
    let parts: Vec<_> = parts.map(Ok).collect();
    futures_util::stream::iter(parts)
        .map_ok(move |at: usize| bytes[at..bytes.len().min(at + super::CHUNK)].to_vec())
}
