// SPDX-License-Identifier: AGPL-3.0-only
//! Installation recovery for the PostgreSQL seat and registered product tables.
//! Only the trusted registration supplies SQL identifiers. Archive contents are data.
pub(crate) mod archive;
mod backups;
mod copies;
mod databases;
pub use backups::Backups;
pub use databases::Databases;
pub(crate) mod ledger;
pub(crate) mod postgres;
mod publication;
mod review;
mod sequences;
mod sessions;
pub use sessions::Sessions;
mod search;

use crate::large_files::{Bucket, LargeFiles, Sha256, catalog::Catalog};
use crate::products::identifier;
pub use ledger::{Checkpoint, Ledger, Review, Stage};
use sha2::Digest;
use std::{
    collections::HashSet,
    fs, io,
    path::{Path, PathBuf},
};
use tokio_postgres::{Client, IsolationLevel, Transaction};

const DISPOSABLE: [&str; 4] = [
    "psyche_seat.restore_receipt",
    "psyche_forge.passes",
    "psyche_links.generations",
    "psyche_links.edges",
];
const MEMORIES: &str = "psyche_seat.memories";
/// Schedules, deliveries and approvals, then the sources that they came from.
/// An installation has them only if a product keeps them in PostgreSQL.
const BACKEND: [&str; 2] = ["psyche_backend.rows", "psyche_backend.links"];
/// What a target makes for itself: its versions, the grants to its own logins and
/// which stores came out of a backup.
const BACKEND_LOCAL: [&str; 3] = [
    "psyche_backend.migrations",
    "psyche_backend.access",
    postgres::RESTORED,
];
/// The conversations of an installation that keeps them in PostgreSQL. They come
/// back as they were: nothing derived can rebuild them.
const SESSIONS: [&str; 2] = ["psyche_session.sessions", "psyche_session.lines"];
/// What the Git server adds to the repositories, in foreign-key order. A backup
/// has these once the server was opened, and an older one has none.
const FORGE: [&str; 7] = [
    "psyche_forge.areas",
    "psyche_forge.items",
    "psyche_forge.pulls",
    "psyche_forge.remarks",
    "psyche_forge.checks",
    "psyche_forge.verdicts",
    "psyche_forge.versions",
];

/// Who holds which large file. Every installation that keeps any has it in its
/// plan without naming it.
const FILES: &str = "psyche_files.objects";

/// What devices captured, and when. An installation has them only if its owner
/// turned capture on.
const CAPTURE: [&str; 3] = [
    "psyche_capture.originals",
    "psyche_capture.coverage",
    "psyche_capture.recorders",
];

/// The originals of messages that were read in, in foreign-key order. An
/// installation has them only if it reads messages.
const INGEST: [&str; 5] = [
    "psyche_ingest.accounts",
    "psyche_ingest.rooms",
    "psyche_ingest.messages",
    "psyche_ingest.versions",
    "psyche_ingest.attachments",
];

/// What is collected to teach models later, in the order of its references. An
/// installation has them only if it collects.
const CORPUS: [&str; 7] = [
    "psyche_corpus.scopes",
    "psyche_corpus.blobs",
    "psyche_corpus.episodes",
    "psyche_corpus.steps",
    "psyche_corpus.refs",
    "psyche_corpus.signals",
    "psyche_corpus.datasets",
];

/// Tables that an installation has only if it uses them.
struct Optional {
    tables: &'static [&'static str],
    /// What a target makes for itself: its versions and the grants to its own logins.
    local: &'static [&'static str],
    /// How many versions of the tables this program knows.
    versions: usize,
    /// Held while the tables are installed.
    lock: &'static str,
    role: Option<Role>,
}

const OPTIONAL: [Optional; 5] = [
    Optional {
        tables: &CORPUS,
        local: &["psyche_corpus.migrations"],
        versions: crate::schema::CORPUS.len(),
        lock: crate::schema::CORPUS_LOCK,
        role: None,
    },
    Optional {
        tables: &SESSIONS,
        local: &["psyche_session.migrations"],
        versions: crate::schema::SESSION.len(),
        lock: crate::schema::SESSION_LOCK,
        role: None,
    },
    Optional {
        tables: &[FILES],
        local: &["psyche_files.migrations"],
        versions: crate::schema::FILES.len(),
        lock: crate::schema::FILES_LOCK,
        role: Some(Role::Files),
    },
    Optional {
        tables: &CAPTURE,
        local: &["psyche_capture.migrations"],
        versions: crate::schema::CAPTURE.len(),
        lock: crate::schema::CAPTURE_LOCK,
        role: None,
    },
    Optional {
        tables: &INGEST,
        local: &["psyche_ingest.migrations", "psyche_ingest.access"],
        versions: crate::schema::INGEST.len(),
        lock: crate::schema::INGEST_LOCK,
        role: None,
    },
];

/// A schema that an installation has only if it uses it, every table that it may
/// have there, and how many versions of it this program knows.
struct Known {
    schema: &'static str,
    tables: Vec<&'static str>,
    versions: usize,
}

fn known() -> Vec<Known> {
    let optional = OPTIONAL
        .iter()
        .map(|store| (store.tables, store.local, store.versions));
    let backend = (
        &BACKEND[..],
        &BACKEND_LOCAL[..],
        crate::schema::BACKEND.len(),
    );
    optional
        .chain([backend])
        .map(|(tables, local, versions)| Known {
            schema: tables[0].split('.').next().unwrap_or_default(),
            tables: [tables, local].concat(),
            versions,
        })
        .collect()
}

/// Tables of Psyche that a set holds only if they have rows.
fn optional(name: &str) -> bool {
    name == MEMORIES
        || BACKEND.contains(&name)
        || OPTIONAL.iter().any(|store| store.tables.contains(&name))
}

pub(crate) type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("the recovery ledger is missing, stale or belongs to another installation")]
    Ledger,
    #[error("a recovery or external action is in progress")]
    Busy,
    #[error("permissions and schedules need review")]
    ReviewRequired,
    #[error("this delivery has already started; reconcile its receipt")]
    AlreadyStarted,
    #[error("this delivery has already arrived")]
    AlreadyDelivered,
    #[error("the delivery ledger holds attempts in the unknown format {0}; nothing is sent")]
    Format(String),
    #[error("invalid product table registration")]
    Registration,
    #[error("expected an empty destination")]
    Occupied,
    #[error("missing or inconsistent recovery data: {0}")]
    Mismatch(String),
    // The code alone. A message can quote private text.
    #[error("PostgreSQL recovery failed{}", .0.code().map_or(String::new(), |c| format!(" ({})", c.code())))]
    Database(#[from] tokio_postgres::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    File(#[from] crate::large_files::TakeError),
    #[error(transparent)]
    Catalog(#[from] crate::large_files::catalog::CatalogError),
    #[error(transparent)]
    Object(#[from] crate::large_files::LargeFilesError),
}

pub(crate) fn digest(bytes: &[u8]) -> Sha256 {
    Sha256(sha2::Sha256::digest(bytes).into())
}

/// Conversation, Derived and Files rows have (seat bigint, source text).
/// Originals have independent provenance, e.g. events in the simulated world.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Conversation,
    Permission,
    Unfinished,
    Schedule,
    Derived,
    Files,
    Original,
}

#[derive(Clone)]
pub(crate) struct Table {
    pub(crate) name: String,
    pub(crate) role: Option<Role>,
    pub(crate) registered: bool,
}

#[derive(Clone)]
pub struct Plan {
    set_id: Option<String>,
    pub(crate) tables: Vec<Table>,
    pub(crate) forge: Option<crate::forge::Forge>,
    sessions: Option<std::sync::Arc<dyn Sessions>>,
}

pub(crate) struct Scratch(pub(crate) PathBuf);
impl Scratch {
    pub(crate) fn new(root: &Path) -> Result<Self> {
        Self::create(root.join(format!(".stage-{}", uuid::Uuid::new_v4())))
    }

    /// Named after the ledger and the destination, so that the next attempt
    /// removes what a killed one left, and nobody else's folder. The caller
    /// must hold the lock of the ledger.
    fn beside(dest: &Path, ledger: uuid::Uuid) -> Result<Self> {
        let dir = staging(dest, ledger)?;
        remove(&dir)?;
        Self::create(dir)
    }

    fn create(dir: PathBuf) -> Result<Self> {
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&dir)?;
        Ok(Self(dir))
    }
}

fn staging(dest: &Path, ledger: uuid::Uuid) -> Result<PathBuf> {
    let mut name = std::ffi::OsString::from(format!(".stage-{}-", ledger.simple()));
    name.push(dest.file_name().ok_or(Error::Occupied)?);
    Ok(dest.with_file_name(name))
}

fn remove(folder: &Path) -> Result<()> {
    match fs::remove_dir_all(folder) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Plan {
    /// Register in foreign-key order. Engine tables cannot be reclassified by a product.
    pub fn new(product: &[(&str, Role)]) -> Result<Self> {
        let mut tables: Vec<_> = [
            "recovery",
            "seats",
            "journals",
            "engines",
            "attempts",
            "streaks",
            "completions",
            "sources",
            "records",
            "edges",
        ]
        .into_iter()
        .map(|t| Table {
            name: format!("psyche_seat.{t}"),
            role: None,
            registered: false,
        })
        .collect();
        for &(name, role) in product {
            let Some((schema, table)) = name.split_once('.') else {
                return Err(Error::Registration);
            };
            if !identifier(schema)
                || !identifier(table)
                || schema.starts_with("psyche_")
                || schema.starts_with("pg_")
                || tables.iter().any(|t| t.name == name)
            {
                return Err(Error::Registration);
            }
            tables.push(Table {
                name: name.to_owned(),
                role: Some(role),
                registered: false,
            });
        }
        if !product.is_empty()
            && [
                Role::Conversation,
                Role::Permission,
                Role::Unfinished,
                Role::Schedule,
            ]
            .iter()
            .any(|r| !product.iter().any(|(_, role)| role == r))
        {
            return Err(Error::Registration);
        }
        Ok(Self {
            set_id: None,
            tables,
            forge: None,
            sessions: None,
        })
    }

    async fn snapshot<'a>(
        &self,
        db: &'a mut Client,
        freeze: bool,
    ) -> Result<(Transaction<'a>, Self)> {
        let tx = db
            .build_transaction()
            .isolation_level(IsolationLevel::RepeatableRead)
            .start()
            .await?;
        // Lock the host tables and registry before the first snapshot.
        // Product writers have no TRUNCATE privilege. Registration is frozen
        // while we discover and lock their relations. Normal writes can continue.
        // EXCLUSIVE also prevents SELECT FOR UPDATE from holding a seat row
        // while it waits for the upgrade to let it write.
        let mode = if freeze { "EXCLUSIVE" } else { "ACCESS SHARE" };
        self.lock_tables(&tx, mode).await?;
        let mut absent = Vec::new();
        for store in &OPTIONAL {
            if !postgres::lock_found(&tx, store.tables, mode).await? {
                absent.push(store);
            }
        }
        postgres::configure(&tx).await?;
        postgres::check_known(&tx).await?;
        if freeze {
            for store in absent {
                postgres::keep_out(&tx, store).await?;
            }
        }
        let plan = self.registered(&tx, mode, None).await?;
        if self.set_id.is_some() {
            plan.check_inventory(&tx).await?;
            plan.check_sources(&tx, false).await?;
        }
        Ok((tx, plan))
    }

    /// Remove large files that nothing in the installation has named for a week.
    /// The tables of this plan and of every registered product protect what
    /// they point to.
    pub async fn collect(&self, db: &mut Client, catalog: &Catalog) -> Result<usize> {
        let (tx, mut plan) = self.snapshot(db, false).await?;
        // The catalog looks at its own rows one by one.
        plan.tables.retain(|table| table.name != FILES);
        let mut held = HashSet::new();
        for key in plan.objects(&tx).await?.keys() {
            if let (Bucket::Files, sha256) = archive::object(key)? {
                held.insert(sha256);
            }
        }
        tx.commit().await?;
        Ok(catalog.collect(&held).await?.len())
    }

    /// A failed capture has no seal in the independent ledger and cannot be restored.
    pub async fn capture(
        &self,
        db: &mut Client,
        files: &LargeFiles,
        set: &Path,
        log: &Ledger,
    ) -> Result<()> {
        let _pins = files.using_all([]).await;
        let capture = self.capture_sessions()?;
        let (tx, plan) = self.snapshot(db, false).await?;
        let seal = plan
            .write(&tx, files, set, log.id(), capture.bytes())
            .await?;
        tx.commit().await?;
        log.capture_lock().await?.seal(&seal)
    }

    /// Verify every database and file part without opening the target.
    pub async fn verify(&self, set: &Path, log: &Ledger) -> Result<()> {
        // Offline hashing can take minutes. Withdrawals and dispatches only
        // need to wait for the read of the append-only seals.
        let seals = log.capture_lock().await?.seals.clone();
        self.inspect(set, &seals, self.set_id.is_none()).await?;
        log.capture_lock().await?;
        Ok(())
    }

    /// The caller supplies an offline, freshly migrated database and a new folder.
    /// Hold the same lock as withdrawals and outgoing acts through publication.
    pub async fn restore(
        &self,
        target: &mut Client,
        set: &Path,
        dest: &Path,
        log: &Ledger,
    ) -> Result<Review> {
        let _sessions = self.sessions.as_ref().map(|s| s.lock()).transpose()?;
        let mut guard = log.lock()?;
        let manifest = self.inspect(set, &guard.seals, true).await?;
        let dest = std::path::absolute(dest)?;
        let replacing = dest.try_exists()?;
        if replacing {
            let tx = target.transaction().await?;
            postgres::configure(&tx).await?;
            if let Some(review) = publication::resume(&tx, &guard, manifest.hash, &dest).await? {
                self.lock_tables(&tx, "ACCESS EXCLUSIVE").await?;
                let imported = self.registered(&tx, "ACCESS EXCLUSIVE", None).await?;
                imported.check_import(&tx, review).await?;
                if !guard.changed_since_restore {
                    imported.finish_search(&tx, review).await?;
                    tx.commit().await?;
                    publication::finish(&dest)?;
                    crate::wal::nudge(target).await;
                    return Ok(review);
                }
                // A later forget requires the whole replay, including journal
                // copies. Commit the rollback first so
                // another interruption always finds a recognizable state.
                imported.empty(&tx).await?;
            }
            tx.commit().await?;
        }
        let tx = target.transaction().await?;
        let restored = self.restore_target(&tx, &manifest).await?;
        restored.load(&tx, set, &manifest, &guard, None).await?;
        // A failed transfer or interrupted Git rebuild must not publish a
        // partially populated destination. Keep staging on its filesystem.
        let scratch = Scratch::beside(&dest, log.id())?;
        let staged = scratch.0.join("data");
        restored.restore_files(&tx, set, &staged).await?;
        self.restore_sessions(&tx, &manifest, &staged, &guard)
            .await?;
        crate::links::restore_dependencies(&tx).await?;
        self.restore_git(&tx, set, &staged, &manifest.bundles)
            .await?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&staged, fs::Permissions::from_mode(0o700))?;
        }
        if replacing {
            publication::resume(&tx, &guard, manifest.hash, &dest).await?;
            fs::rename(&dest, scratch.0.join("aborted"))?;
        }
        let review =
            publication::publish(tx, &mut guard, manifest.hash, &staged, &dest, &restored).await?;
        search::finalize(target, self, review).await?;
        publication::finish(&dest)?;
        // The import wrote the set's text to the target's log before the
        // replay removed what was withdrawn since.
        crate::wal::nudge(target).await;
        Ok(review)
    }

    /// Quiesce writers through the rehearsal. Only start the core's upgrade after
    /// the fresh copy, including any replayed withdrawals, matches the source.
    pub async fn upgrade<T>(
        &self,
        source: &mut Client,
        empty: &mut Client,
        files: &LargeFiles,
        set: &Path,
        log: &Ledger,
        start: impl AsyncFnOnce(&Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        let _pins = files.using_all([]).await;
        let capture = self.capture_sessions()?;
        let (live, plan) = self.snapshot(source, true).await?;
        let mut guard = log.lock()?;
        guard.seal(
            &plan
                .write(&live, files, set, log.id(), capture.bytes())
                .await?,
        )?;
        let manifest = self.inspect(set, &guard.seals, true).await?;
        let trial = empty.transaction().await?;
        let restored = self.restore_target(&trial, &manifest).await?;
        restored
            .load(&trial, set, &manifest, &guard, Some(&live))
            .await?;
        let trial_scratch = Scratch::new(set.parent().ok_or(Error::Occupied)?)?;
        let trial_files = trial_scratch.0.join("data");
        restored.restore_files(&trial, set, &trial_files).await?;
        self.restore_sessions(&trial, &manifest, &trial_files, &guard)
            .await?;
        crate::links::restore_dependencies(&trial).await?;
        self.restore_git(&trial, set, &trial_files, &manifest.bundles)
            .await?;
        tokio::fs::remove_dir_all(trial_files).await?;
        trial.rollback().await?;
        let result = start(&live).await?;
        live.commit().await?;
        Ok(result)
    }
}

#[cfg(test)]
#[test]
fn a_staging_folder_replaces_only_our_own() {
    let root = tempfile::tempdir().unwrap();
    let dest = root.path().join("recovered");
    let (ours, other) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    let stranger = root.path().join(".stage-recovered");
    fs::create_dir(&stranger).unwrap();
    let neighbour = Scratch::beside(&dest, other).unwrap();
    let killed = Scratch::beside(&dest, ours).unwrap();
    fs::write(killed.0.join("withdrawn"), "text").unwrap();
    std::mem::forget(killed);
    let next = Scratch::beside(&dest, ours).unwrap();
    assert_eq!(fs::read_dir(&next.0).unwrap().count(), 0);
    assert!(stranger.exists() && neighbour.0.exists());
}
