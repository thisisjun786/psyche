// SPDX-License-Identifier: AGPL-3.0-only
#![doc = include_str!("../README.md")]
mod link;
pub use link::away;
mod purge;
mod writer;

use link::{Link, failed, ours};
use psys_outlets::{
    BoxFuture,
    store::{Library, StoreError},
};
use psys_session_journal::{
    FileJournal, Journals, Originals, SessionStore, Sessions, identity,
    journals::{Copying, Editing, Edition},
    take_file_journals,
};
use psys_types::{Json, Owner, SessionKey};
use std::{
    any::Any,
    io,
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};
use tokio::{runtime::Runtime, sync::Mutex};
use tokio_postgres::Config;

/// How long a file that another program holds is waited for.
const IMPORT_WAIT: Duration = Duration::from_secs(3);

type Result<T> = std::result::Result<T, StoreError>;

/// Keeps whatever the database needs, such as a server of its own, running.
pub type Lease = Arc<dyn Any + Send + Sync>;

/// The journals of one store in PostgreSQL. Clones share their connections.
#[derive(Clone)]
pub struct PgJournals(Arc<Inner>);

struct Inner {
    /// Apart from the caller's executor, so that the blocking calls of
    /// [`Journals`] are safe inside one.
    runtime: Option<Runtime>,
    config: Config,
    store: String,
    folder: PathBuf,
    reader: Mutex<Option<Link>>,
    _lease: Option<Lease>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        // The last handle can go inside another executor, where waiting panics.
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

/// What [`PgJournals::import_files`] did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Imported {
    pub sessions: usize,
    /// Files that stay as they were, because they are damaged, come from a newer
    /// version, or differ from a session of the same name in the database.
    pub kept: Vec<PathBuf>,
}

fn full_io(error: StoreError) -> io::Error {
    io::Error::other(match error {
        StoreError::Unsure(reason) => reason,
        StoreError::Taken => "the session is in use".into(),
        StoreError::Damaged { seq } => format!("line {seq} of the session is damaged"),
        StoreError::Newer { version } => format!("the session needs version {version}"),
    })
}

fn nameless(key: &SessionKey) -> bool {
    key.name.contains('\0')
}

fn bodies(lines: &[Json]) -> Vec<&str> {
    lines.iter().map(|line| line.0.as_str()).collect()
}

/// The lines of a row set of `seq` and `body`, which must count from one.
fn in_order(rows: &[tokio_postgres::Row]) -> Result<Vec<Json>> {
    let mut lines = Vec::with_capacity(rows.len());
    for row in rows {
        let next = lines.len() as u64 + 1;
        if row.get::<_, i64>(0) != next as i64 {
            return Err(StoreError::Damaged { seq: next });
        }
        lines.push(Json(row.get(1)));
    }
    Ok(lines)
}

const FIND: &str = "SELECT id,session FROM psyche_session.sessions
    WHERE store=$1 AND owner=$2 AND name=$3";
const LINES: &str = "SELECT seq,body FROM psyche_session.lines WHERE session=$1 ORDER BY seq";

struct Found {
    id: i64,
}

impl PgJournals {
    /// Bring the tables up to this version and use the journals of `store`, which
    /// names one installation for good. Attached files stay in `folder`.
    /// Credentials are never logged.
    ///
    /// # Errors
    /// Fails if the database is unreachable or a newer version made its tables.
    pub fn open(
        mut config: Config,
        store: &str,
        folder: impl Into<PathBuf>,
        lease: Option<Lease>,
    ) -> Result<Self> {
        link::patient(&mut config);
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("psyche-session-pg")
            .enable_all()
            .build()
            .map_err(|e| StoreError::Unsure(e.to_string()))?;
        let journals = Self(Arc::new(Inner {
            runtime: Some(runtime),
            config,
            store: store.to_owned(),
            folder: folder.into(),
            reader: Mutex::new(None),
            _lease: lease,
        }));
        let inner = journals.0.clone();
        journals.wait(async move {
            let mut link = Link::connect(&inner).await?;
            let tx = link.client.transaction().await.map_err(failed)?;
            psys_storage::schema::install_session(&tx)
                .await
                .map_err(|error| match error {
                    psys_storage::schema::Error::Database(error) => failed(error),
                    error => StoreError::Unsure(error.to_string()),
                })?;
            tx.commit().await.map_err(failed)?;
            *inner.reader.lock().await = Some(link);
            Ok(())
        })?;
        Ok(journals)
    }

    /// The session directory of this crate over these journals.
    #[must_use]
    pub fn sessions(&self) -> Sessions {
        Sessions::with_journals(&self.0.folder, Arc::new(self.clone()))
    }

    /// Move the file journals of the folder in, each with its title. A file is
    /// renamed to `.jsonl.imported` once its lines are on disk here, and never
    /// deleted. Repeat this at every opening: without files it costs one look.
    ///
    /// # Errors
    /// Fails with `Taken` while another program has one of the files open. One
    /// that only moves the same files is waited for.
    pub fn import_files(&self) -> Result<Imported> {
        let mut sessions = 0;
        let started = Instant::now();
        loop {
            let kept = take_file_journals(&self.0.folder, |journal| {
                let taken = self.import(journal)?;
                sessions += usize::from(taken);
                Ok(taken)
            });
            match kept {
                Err(StoreError::Taken) if started.elapsed() < IMPORT_WAIT => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                kept => {
                    return Ok(Imported {
                        sessions,
                        kept: kept?,
                    });
                }
            }
        }
    }

    fn import(&self, journal: &FileJournal) -> Result<bool> {
        if nameless(&journal.key) || journal.title.as_ref().is_some_and(|t| t.contains('\0')) {
            return Ok(false);
        }
        let (inner, key, lines) = (self.0.clone(), journal.key.clone(), journal.lines.clone());
        let title = journal.title.clone();
        let tail = journal.doubtful_tail.map(|n| n as i64);
        self.wait(async move {
            let mut reader = inner.reader(&key.owner).await?;
            let link = reader.as_mut().ok_or_else(ours)?;
            let tx = link.client.transaction().await.map_err(failed)?;
            if let Some(id) = insert(&tx, &inner.store, &key, &lines).await? {
                let sql =
                    "UPDATE psyche_session.sessions SET title=$2,doubtful_tail=$3 WHERE id=$1";
                tx.execute(sql, &[&id, &title, &tail])
                    .await
                    .map_err(failed)?;
                tx.commit().await.map_err(failed)?;
                return Ok(true);
            }
            // A stop between the commit and the rename leaves the same lines.
            let found = find(&tx, &inner.store, &key).await?.ok_or_else(ours)?;
            let stored = in_order(&tx.query(LINES, &[&found.id]).await.map_err(failed)?)?;
            Ok(stored.starts_with(&lines))
        })
    }

    /// Run on the runtime of this store, and block the calling thread alone.
    fn wait<T: Send + 'static>(
        &self,
        work: impl Future<Output = Result<T>> + Send + 'static,
    ) -> Result<T> {
        let (done, result) = mpsc::sync_channel(1);
        self.0.handle()?.spawn(async move {
            let _ = done.send(work.await);
        });
        result.recv().unwrap_or_else(|_| Err(ours()))
    }

    /// Read on the shared connection. Repeat once on a new one if it broke.
    fn read<T: Send + 'static>(
        &self,
        owner: &Owner,
        work: impl for<'a> Fn(&'a tokio_postgres::Client, &'a str) -> BoxFuture<'a, Result<T>>
        + Send
        + Sync
        + 'static,
    ) -> Result<T> {
        let (inner, owner) = (self.0.clone(), owner.clone());
        self.wait(async move {
            let mut again = true;
            loop {
                let mut reader = inner.reader(&owner).await?;
                let link = reader.as_mut().ok_or_else(ours)?;
                let result = work(&link.client, &inner.store).await;
                if result.is_ok() || !link.client.is_closed() || !again {
                    return result;
                }
                again = false;
            }
        })
    }
}

impl Inner {
    fn handle(&self) -> Result<tokio::runtime::Handle> {
        let runtime = self.runtime.as_ref().ok_or_else(ours)?;
        Ok(runtime.handle().clone())
    }

    /// The shared connection, bound to this owner.
    async fn reader(&self, owner: &Owner) -> Result<tokio::sync::MutexGuard<'_, Option<Link>>> {
        let mut reader = self.reader.lock().await;
        if reader.as_ref().is_none_or(|link| link.client.is_closed()) {
            *reader = Some(Link::connect(self).await?);
        }
        if let Some(link) = reader.as_mut() {
            link.of(owner).await?;
        }
        Ok(reader)
    }
}

async fn find(
    db: &impl tokio_postgres::GenericClient,
    store: &str,
    key: &SessionKey,
) -> Result<Option<Found>> {
    let owner = link::digest(&key.owner);
    let row = db
        .query_opt(FIND, &[&store, &owner, &key.name])
        .await
        .map_err(failed)?;
    let Some(row) = row else { return Ok(None) };
    let named: serde_json::Value = serde_json::from_str(row.get(1)).map_err(|_| ours())?;
    if named != identity(key) {
        return Err(StoreError::Taken);
    }
    Ok(Some(Found { id: row.get(0) }))
}

/// A new session with these lines. `None` if the name is taken.
async fn insert(
    db: &impl tokio_postgres::GenericClient,
    store: &str,
    key: &SessionKey,
    lines: &[Json],
) -> Result<Option<i64>> {
    let sql = "INSERT INTO psyche_session.sessions(store,owner,name,session,last)
        VALUES ($1,$2,$3,$4,$5) ON CONFLICT (store,owner,name) DO NOTHING RETURNING id";
    let owner = link::digest(&key.owner);
    let (named, last) = (identity(key).to_string(), lines.len() as i64);
    let row = db
        .query_opt(sql, &[&store, &owner, &key.name, &named, &last])
        .await
        .map_err(failed)?;
    let Some(row) = row else { return Ok(None) };
    let id: i64 = row.get(0);
    let sql = "INSERT INTO psyche_session.lines(session,seq,body)
        SELECT $1,n,body FROM unnest($2::text[]) WITH ORDINALITY t(body,n)";
    db.execute(sql, &[&id, &bodies(lines)])
        .await
        .map_err(failed)?;
    Ok(Some(id))
}

/// Forks, purges and edits of one owner wait for each other, so that no copy of
/// old words is published after they went.
async fn alone(tx: &tokio_postgres::Transaction<'_>, store: &str, owner: &Owner) -> Result<()> {
    let name = format!("psyche_session/{store}/{}", link::digest(owner));
    let sql = "SELECT pg_advisory_xact_lock(hashtextextended($1,0))";
    tx.execute(sql, &[&name]).await.map_err(failed)?;
    Ok(())
}

async fn rewrite(
    tx: &tokio_postgres::Transaction<'_>,
    id: i64,
    changes: &[(u64, &Json)],
) -> Result<()> {
    let seqs: Vec<i64> = changes.iter().map(|(seq, _)| *seq as i64).collect();
    let texts: Vec<&str> = changes.iter().map(|(_, line)| line.0.as_str()).collect();
    let sql = "UPDATE psyche_session.lines l SET body=new.body
        FROM unnest($2::bigint[],$3::text[]) new(seq,body) WHERE l.session=$1 AND l.seq=new.seq";
    let changed = tx
        .execute(sql, &[&id, &seqs, &texts])
        .await
        .map_err(failed)?;
    if changed != changes.len() as u64 {
        return Err(StoreError::Taken);
    }
    Ok(())
}

impl Journals for PgJournals {
    fn list(&self, owner: &Owner) -> Result<Vec<(String, Option<Edition>)>> {
        let digest = link::digest(owner);
        self.read(owner, move |db, store| {
            let digest = digest.clone();
            Box::pin(async move {
                let sql = "SELECT name,id,edition FROM psyche_session.sessions
                    WHERE store=$1 AND owner=$2 ORDER BY name";
                let rows = db.query(sql, &[&store, &digest]).await.map_err(failed)?;
                let edition = |row: &tokio_postgres::Row| {
                    format!("{}/{}", row.get::<_, i64>(1), row.get::<_, i64>(2))
                };
                Ok(rows
                    .iter()
                    .map(|row| (row.get(0), Some(edition(row))))
                    .collect())
            })
        })
    }

    fn lines(&self, key: &SessionKey) -> Result<Vec<Json>> {
        let wanted = key.clone();
        self.read(&key.owner, move |db, store| {
            let key = wanted.clone();
            Box::pin(async move {
                let found = find(db, store, &key).await?.ok_or_else(missing)?;
                in_order(&db.query(LINES, &[&found.id]).await.map_err(failed)?)
            })
        })
    }

    fn first(&self, key: &SessionKey) -> Result<Option<Json>> {
        let wanted = key.clone();
        self.read(&key.owner, move |db, store| {
            let key = wanted.clone();
            Box::pin(async move {
                let found = find(db, store, &key).await?.ok_or_else(missing)?;
                let sql = "SELECT body FROM psyche_session.lines WHERE session=$1 AND seq=1";
                let row = db.query_opt(sql, &[&found.id]).await.map_err(failed)?;
                Ok(row.map(|row| Json(row.get(0))))
            })
        })
    }

    fn title(&self, key: &SessionKey) -> Result<Option<String>> {
        let wanted = key.clone();
        self.read(&key.owner, move |db, store| {
            let key = wanted.clone();
            Box::pin(async move {
                let sql = "SELECT title FROM psyche_session.sessions
                    WHERE store=$1 AND owner=$2 AND name=$3";
                let owner = link::digest(&key.owner);
                let row = db
                    .query_opt(sql, &[&store, &owner, &key.name])
                    .await
                    .map_err(failed)?;
                Ok(row.and_then(|row| row.get(0)))
            })
        })
    }

    fn set_title(&self, key: &SessionKey, title: &str) -> io::Result<()> {
        if title.contains('\0') {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let (wanted, title) = (key.clone(), title.to_owned());
        let changed = self.read(&key.owner, move |db, store| {
            let (key, title) = (wanted.clone(), title.clone());
            Box::pin(async move {
                let sql = "UPDATE psyche_session.sessions SET title=$4
                    WHERE store=$1 AND owner=$2 AND name=$3";
                let owner = link::digest(&key.owner);
                db.execute(sql, &[&store, &owner, &key.name, &title])
                    .await
                    .map_err(failed)
            })
        });
        match changed.map_err(full_io)? {
            0 => Err(io::ErrorKind::NotFound.into()),
            _ => Ok(()),
        }
    }

    fn create(
        &self,
        key: &SessionKey,
        library: Option<&Arc<dyn Library>>,
    ) -> io::Result<SessionStore> {
        if nameless(key) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let (inner, wanted) = (self.0.clone(), key.clone());
        let made = self.wait(async move {
            let reader = inner.reader(&wanted.owner).await?;
            let link = reader.as_ref().ok_or_else(ours)?;
            insert(&link.client, &inner.store, &wanted, &[]).await
        });
        match made.map_err(full_io)? {
            None => Err(io::ErrorKind::AlreadyExists.into()),
            Some(_) => Ok(self.store(key, library)),
        }
    }

    fn resume(
        &self,
        key: &SessionKey,
        library: Option<&Arc<dyn Library>>,
    ) -> io::Result<SessionStore> {
        self.found(key)?;
        Ok(self.store(key, library))
    }

    fn held(&self, key: &SessionKey) -> io::Result<bool> {
        let id = self.found(key)?;
        let free = self.read(&key.owner, move |db, _| {
            Box::pin(async move {
                // Taken and given back within this statement.
                let sql = "SELECT pg_try_advisory_xact_lock_shared(hashtextextended($1,0))";
                let row = db.query_one(sql, &[&link::lock_name(id)]).await;
                Ok(row.map_err(failed)?.get::<_, bool>(0))
            })
        });
        free.map(|free| !free).map_err(full_io)
    }

    fn fork<'a>(
        &'a self,
        from: &'a SessionKey,
        to: &'a SessionKey,
        copy: Copying,
    ) -> BoxFuture<'a, Result<()>> {
        let (inner, from, to) = (self.0.clone(), from.clone(), to.clone());
        Box::pin(async move {
            if nameless(&to) || from.owner != to.owner {
                return Err(StoreError::Unsure("a fork keeps its owner".into()));
            }
            let work = inner.handle()?.spawn(async move {
                let mut reader = inner.reader(&from.owner).await?;
                let link = reader.as_mut().ok_or_else(ours)?;
                let tx = link.client.transaction().await.map_err(failed)?;
                alone(&tx, &inner.store, &from.owner).await?;
                let source = find(&tx, &inner.store, &from).await?.ok_or_else(missing)?;
                let lines = in_order(&tx.query(LINES, &[&source.id]).await.map_err(failed)?)?;
                let lines = copy(lines)?;
                insert(&tx, &inner.store, &to, &lines)
                    .await?
                    .ok_or(StoreError::Taken)?;
                tx.commit().await.map_err(failed)
            });
            work.await.unwrap_or_else(|_| Err(ours()))
        })
    }

    fn edit(&self, key: &SessionKey, change: Editing) -> Result<usize> {
        let (inner, key) = (self.0.clone(), key.clone());
        self.wait(async move {
            let mut reader = inner.reader(&key.owner).await?;
            let link = reader.as_mut().ok_or_else(ours)?;
            let tx = link.client.transaction().await.map_err(failed)?;
            alone(&tx, &inner.store, &key.owner).await?;
            let found = find(&tx, &inner.store, &key).await?.ok_or_else(missing)?;
            // A writer waits for this row, and its next line comes after the edit.
            let sql = "UPDATE psyche_session.sessions SET edition=edition+1 WHERE id=$1";
            tx.execute(sql, &[&found.id]).await.map_err(failed)?;
            let lines = in_order(&tx.query(LINES, &[&found.id]).await.map_err(failed)?)?;
            let changes = change(&lines)?;
            if changes.is_empty() {
                return Ok(0);
            }
            let list: Vec<_> = changes.iter().map(|(seq, line)| (*seq, line)).collect();
            rewrite(&tx, found.id, &list).await?;
            tx.commit().await.map_err(failed)?;
            Ok(changes.len())
        })
    }
}

fn missing() -> StoreError {
    StoreError::Unsure("the session does not exist".into())
}

impl PgJournals {
    fn store(&self, key: &SessionKey, library: Option<&Arc<dyn Library>>) -> SessionStore {
        let originals = Originals::of(&self.0.folder, &key.owner, library.cloned());
        SessionStore::new(writer::PgStore::new(self.0.clone(), key.clone(), originals))
    }

    fn found(&self, key: &SessionKey) -> io::Result<i64> {
        let wanted = key.clone();
        let found = self.read(&key.owner, move |db, store| {
            let key = wanted.clone();
            Box::pin(async move { find(db, store, &key).await })
        });
        let found = found.map_err(full_io)?;
        found
            .map(|found| found.id)
            .ok_or_else(|| io::ErrorKind::NotFound.into())
    }

    /// Where the attached files are.
    #[must_use]
    pub fn folder(&self) -> &Path {
        &self.0.folder
    }
}
