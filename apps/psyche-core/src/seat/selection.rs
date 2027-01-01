// SPDX-License-Identifier: AGPL-3.0-only
use super::{FileSeat, engines};
use crate::{cli::Exit, database, program::Failure, recall::RecallIndex, views::Views};
use psys_kit::{exclusions::RuleLog, seat::CoreSeat};
use psys_ledger_pg::{Journal, PostgresSeat, local_config};
use psys_session_journal::Sessions;
use psys_session_journal_pg::Lease;
use psys_storage::recovery::{Checkpoint, Ledger};
use std::{
    env,
    ffi::OsStr,
    fs::{self, File},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

pub(crate) const MARKER: &str = "engines.postgres";
const INVALID: &str = database::INVALID;

/// A folder keeps this marker from its first PostgreSQL connection on.
pub(crate) fn connected(dir: &Path) -> bool {
    dir.join(MARKER).symlink_metadata().is_ok()
}

fn unavailable(_: impl Sized) -> Failure {
    Failure::new(Exit::Session, "cannot open engine storage for this folder")
}

// The trusted host retains both values outside the backup. Never infer a
// checkpoint from the restored files or initialize a missing ledger here.
pub(crate) fn recovery(postgres: bool) -> Result<Option<Ledger>, Failure> {
    let invalid = || {
        Failure::new(
            Exit::Config,
            "PostgreSQL recovery requires PSYCHE_SEAT_POSTGRES, an absolute PSYCHE_RECOVERY_DIR and PSYCHE_RECOVERY_CHECKPOINT (UUID:SHA256)",
        )
    };
    if let Some(path) = env::var_os("PSYCHE_RECOVERY") {
        if !postgres
            || env::var_os("PSYCHE_RECOVERY_DIR").is_some()
            || env::var_os("PSYCHE_RECOVERY_CHECKPOINT").is_some()
        {
            return Err(Failure::new(
                Exit::Config,
                "use PSYCHE_RECOVERY with PostgreSQL and no separate checkpoint settings",
            ));
        }
        return tracked(Path::new(&path)).map(Some);
    }
    let (dir, checkpoint) = match (
        env::var_os("PSYCHE_RECOVERY_DIR"),
        env::var_os("PSYCHE_RECOVERY_CHECKPOINT"),
    ) {
        (None, None) => return Ok(None),
        (Some(dir), Some(mark)) if postgres && Path::new(&dir).is_absolute() => (dir, mark),
        _ => return Err(invalid()),
    };
    let (id, head) = checkpoint
        .to_str()
        .and_then(|s| s.split_once(':'))
        .ok_or_else(invalid)?;
    let floor = Checkpoint {
        ledger: id.parse().map_err(|_| invalid())?,
        head: head.parse().map_err(|_| invalid())?,
    };
    Ledger::open(Path::new(&dir), floor).map(Some).map_err(|_| {
        Failure::new(
            Exit::Session,
            "cannot verify the PostgreSQL recovery ledger",
        )
    })
}

/// Where the operator keeps live data, if `PSYCHE_RECOVERY` names it.
fn recovery_data() -> Result<Option<PathBuf>, Failure> {
    #[derive(serde::Deserialize)]
    struct Paths {
        data: Option<PathBuf>,
    }
    let Some(path) = env::var_os("PSYCHE_RECOVERY") else {
        return Ok(None);
    };
    let paths = fs::read(path).ok();
    let paths = paths.and_then(|bytes| serde_json::from_slice::<Paths>(&bytes).ok());
    match paths {
        Some(Paths { data }) if data.as_ref().is_none_or(|data| data.is_absolute()) => Ok(data),
        _ => Err(Failure::new(
            Exit::Config,
            "invalid PSYCHE_RECOVERY data folder",
        )),
    }
}

// Read only the operator's external ledger location. Never infer either
// path from the journal being restored.
fn tracked(path: &Path) -> Result<Ledger, Failure> {
    #[derive(serde::Deserialize)]
    struct Paths {
        ledger: std::path::PathBuf,
        state: std::path::PathBuf,
    }
    let invalid = || Failure::new(Exit::Config, "invalid PSYCHE_RECOVERY ledger settings");
    let paths: Paths =
        serde_json::from_slice(&fs::read(path).map_err(|_| invalid())?).map_err(|_| invalid())?;
    if !paths.ledger.is_absolute() || !paths.state.is_absolute() {
        return Err(invalid());
    }
    Ledger::open_tracked(&paths.ledger, &paths.state.join("checkpoint")).map_err(|_| {
        Failure::new(
            Exit::Session,
            "cannot verify the PostgreSQL recovery ledger",
        )
    })
}

pub(crate) fn binding(path: &Path) -> Result<Option<Journal>, Failure> {
    match path.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Ok(metadata) if metadata.is_file() => {}
        _ => return Err(unavailable(())),
    }
    let bytes = fs::read(path).map_err(unavailable)?;
    let [id, token]: [String; 2] = serde_json::from_slice(&bytes).map_err(unavailable)?;
    Ok(Some(Journal { id, token }))
}

pub(crate) fn publish(dir: &Path, journal: &Journal) -> io::Result<()> {
    let stage = dir.join("engines.postgres.new");
    match fs::remove_file(&stage) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let mut file = File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&stage)?;
    let bytes = serde_json::to_vec(&[&journal.id, &journal.token])?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    fs::rename(stage, dir.join(MARKER))?;
    File::open(dir)?.sync_all()
}

/// Call before opening a session, even with all background engines disabled.
/// The managed server runs until the last user of the returned seat drops it.
pub(crate) async fn select(
    dir: &Path,
    value: Option<&OsStr>,
    hidden: &mut Vec<String>,
) -> Result<Arc<dyn CoreSeat>, Failure> {
    select_for_chat(dir, value, hidden)
        .await
        .map(|selected| selected.seat)
}

#[derive(Clone)]
/// Exclusion rules in the recovery ledger, which a database restore replays.
struct PolicyLog {
    ledger: Ledger,
    seat: String,
}

impl RuleLog for PolicyLog {
    fn rules(&self, owner: &str) -> io::Result<Option<String>> {
        self.ledger
            .exclusions_for(&self.seat, owner)
            .map_err(io::Error::other)
    }

    fn record(&self, owner: &str, rules: &str) -> io::Result<()> {
        self.ledger
            .exclude(&self.seat, owner, rules)
            .map_err(io::Error::other)
    }
}

pub(crate) struct Selected {
    pub seat: Arc<dyn CoreSeat>,
    pub policy: Option<Arc<dyn RuleLog>>,
    /// Only a folder bound to PostgreSQL has a durable recall index.
    pub index: Option<RecallIndex>,
    pub views: Views,
    /// Where to collect, unless the owner turned that off.
    pub corpus: Option<crate::corpus::Place>,
    /// Where the collection stands, also while nothing is added to it.
    pub collection: Option<crate::corpus::Place>,
    /// The conversations, in the same place as the engine records. Over PostgreSQL
    /// their new originals go to the large-file store, which records who holds them.
    pub db: Sessions,
    /// Where stores beside the engine records go. Only PostgreSQL has room for them.
    pub place: Option<crate::originals::Place>,
}

pub(crate) async fn select_for_chat(
    dir: &Path,
    value: Option<&OsStr>,
    hidden: &mut Vec<String>,
) -> Result<Selected, Failure> {
    let managed = match value {
        Some(value) if value == database::MANAGED => {
            let server = database::server()?;
            Some(database::lease(server).await?)
        }
        _ => None,
    };
    let (address, lease) = managed.unzip();
    let lease = lease.map(|held| Arc::new(held) as Lease);
    let value = address.as_deref().map(OsStr::new).or(value);
    let config = value
        .map(|value| {
            value
                .to_str()
                .and_then(|text| local_config(text).ok())
                .ok_or_else(|| Failure::new(Exit::Config, INVALID))
        })
        .transpose()?;
    let collects = crate::live::switch_or(crate::corpus::SETTING, true)?;
    let ledger = recovery(config.is_some())?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(unavailable)?;
    let sessions = File::open(dir).map_err(unavailable)?;
    sessions.try_lock_shared().map_err(unavailable)?;
    crate::recovery_sessions::ready(dir)?;
    let gate = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(dir.join("engines.backend.lock"))
        .map_err(unavailable)?;
    let marker = dir.join(MARKER);
    let path = dir.join("engines.json");
    let Some((config, secrets)) = config else {
        gate.try_lock_shared().map_err(unavailable)?;
        if binding(&marker)?.is_some() {
            return Err(Failure::new(
                Exit::Config,
                "this folder uses PostgreSQL engine storage; set PSYCHE_SEAT_POSTGRES",
            ));
        }
        let opening = tokio::task::spawn_blocking(move || FileSeat::open(path));
        let result = super::announced(opening).await;
        let file = result.map_err(unavailable)?.map_err(|error| {
            if error.0 == FileSeat::LOCK_TIMEOUT {
                Failure::new(Exit::Session, FileSeat::LOCK_TIMEOUT)
            } else {
                unavailable(error)
            }
        })?;
        // Keep the shared lock until the last consumer drops the file seat.
        let engines = engines();
        return Ok(Selected {
            seat: Arc::new(file.with_kind_policy(move |engine, owner, kind| {
                let _guard = (&gate, &sessions);
                engines.allows(engine, owner, kind)
            })),
            policy: None,
            index: None,
            views: Views::memory(),
            corpus: None,
            collection: None,
            db: Sessions::at(dir),
            place: None,
        });
    };
    // The address of the managed server is no secret, only a private folder.
    let secrets = if lease.is_some() { vec![] } else { secrets };
    hidden.extend(secrets.into_iter().filter(|secret| {
        value == Some(OsStr::new(secret)) || crate::config::mask_credential(secret)
    }));
    // Only first publication requires exclusivity. A live file handle can
    // start writing at any moment, even if its snapshot is currently empty.
    let mut saved = binding(&marker)?;
    if saved.is_none() {
        gate.try_lock().map_err(|_| {
            Failure::new(
                Exit::Session,
                "engine storage is in use; close other sessions first",
            )
        })?;
        saved = binding(&marker)?;
    }
    if FileSeat::has_state(path).map_err(unavailable)? {
        return Err(Failure::new(
            Exit::Session,
            "engines.json already contains engine state; use a new sessions folder for PostgreSQL",
        ));
    }
    let fresh = saved.is_none();
    let ledger_id = ledger.as_ref().map(|log| log.id().to_string());
    let seat = tokio::time::timeout(
        Duration::from_secs(8),
        PostgresSeat::open_journal_with_recovery(config.clone(), saved, ledger_id.as_deref()),
    )
    .await
    .map_err(|_| Failure::new(Exit::Session, "engine storage connection timed out"))?
    .map_err(|_| {
        Failure::new(
            Exit::Session,
            "cannot open PostgreSQL engine storage; check the local server and folder binding",
        )
    })?;
    let journal = seat.journal().ok_or_else(|| unavailable(()))?;
    let policy = ledger.as_ref().map(|log| -> Arc<dyn RuleLog> {
        Arc::new(PolicyLog {
            ledger: log.clone(),
            seat: journal.id.clone(),
        })
    });
    if fresh {
        publish(dir, journal).map_err(unavailable)?;
    }
    // The folder is bound. A session that never uses the index must not keep
    // others from it.
    gate.unlock().map_err(unavailable)?;
    let recovery = recovery_data()?;
    let scheduled = recovery.is_some();
    let files = Arc::new(crate::files::beside(dir, recovery)?);
    let place = crate::originals::Place {
        config: config.clone(),
        files: files.clone(),
    };
    let library = crate::files::originals(config.clone(), &journal.id, files, scheduled).await?;
    let (folder, name, address, held) = (
        dir.to_owned(),
        journal.id.clone(),
        config.clone(),
        lease.clone(),
    );
    let opening =
        tokio::task::spawn_blocking(move || crate::journals::bound(address, &name, &folder, held));
    let db = opening.await.map_err(unavailable)??;
    let db = db.with_library(Some(library));
    let views = Views::postgres(&config, seat.product_seat_id());
    let collection = crate::corpus::Place {
        config: config.clone(),
        seat: journal.id.clone(),
    };
    let corpus = collects.then(|| collection.clone());
    let index = RecallIndex::new(config, journal.id.clone(), seat.product_seat_id(), gate)?;
    // An enrolled seat refuses withdrawal without a log, including when
    // both host settings were omitted. The seat checks enrollment under lock.
    let seat = match ledger {
        Some(log) => seat.with_withdrawal_log(move |id, seat, root| log.withdraw(id, seat, root)),
        None => seat,
    };
    let engines = engines();
    Ok(Selected {
        seat: Arc::new(seat.with_kind_policy(move |engine, owner, kind| {
            let _running = (&lease, &sessions);
            engines.allows(engine, owner, kind)
        })),
        policy,
        index: Some(index),
        views,
        corpus,
        collection: Some(collection),
        db,
        place: Some(place),
    })
}

#[cfg(test)]
mod tests;
