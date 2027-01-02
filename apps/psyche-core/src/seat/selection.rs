// SPDX-License-Identifier: AGPL-3.0-only
use super::{FileSeat, engines};
use crate::{
    cli::Exit, database, pieria::reports::book, program::Failure, recall::RecallIndex, views::Views,
};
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
    time::{Duration, Instant},
};
use tokio_postgres::Config;

mod moving;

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
        let ledger = tracked(Path::new(&path))?;
        // A home that came back from a backup learns the place from its first use.
        let _ = remember_recovery(Path::new(&path));
        return Ok(Some(ledger));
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

/// Where the home says which settings its backups have.
const BACKED_UP: &str = "backups.path";

/// Keep the place of the backup settings, so that a program started without them still
/// finds the ledger that no restore takes back.
///
/// # Errors
/// The home cannot be written to.
pub fn remember_recovery(settings: &Path) -> io::Result<()> {
    remember_in(&crate::config::home().map_err(io::Error::other)?, settings)
}

/// The same for a folder that can become the home.
///
/// # Errors
/// The folder cannot be written to.
pub fn remember_in(home: &Path, settings: &Path) -> io::Result<()> {
    let settings = std::path::absolute(settings)?;
    let text = settings.to_str().ok_or(io::ErrorKind::InvalidInput)?;
    let note = home.join(BACKED_UP);
    if fs::read_to_string(&note).is_ok_and(|known| known == text) {
        return Ok(());
    }
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(home)?;
    let draft = home.join(format!(".{BACKED_UP}-{}", std::process::id()));
    fs::write(&draft, text)?;
    fs::rename(draft, note)
}

/// The settings that the home remembers, unless they or their ledger are gone.
fn remembered() -> Option<PathBuf> {
    #[derive(serde::Deserialize)]
    struct Place {
        ledger: PathBuf,
    }
    let note = crate::config::home().ok()?.join(BACKED_UP);
    let settings = PathBuf::from(fs::read_to_string(note).ok()?);
    let place: Place = serde_json::from_slice(&fs::read(&settings).ok()?).ok()?;
    place.ledger.is_dir().then_some(settings)
}

/// Whether there is a ledger of what went out.
pub(crate) fn keeps_deliveries() -> bool {
    ["PSYCHE_RECOVERY", "PSYCHE_RECOVERY_DIR"]
        .iter()
        .any(|name| env::var_os(name).is_some())
        || remembered().is_some()
}

/// The ledger of what went out. Unlike [`recovery`] this also finds it in a program that was
/// started without `PSYCHE_RECOVERY`.
pub(crate) fn deliveries(postgres: bool) -> Result<Option<Ledger>, Failure> {
    match recovery(postgres)? {
        None => remembered().as_deref().map(tracked).transpose(),
        found => Ok(found),
    }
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

/// Where the binding waits until everything the folder had in files is saved. Only
/// its final name binds the folder.
const STAGE: &str = "engines.postgres.new";

fn stage(dir: &Path, journal: &Journal) -> io::Result<()> {
    let stage = dir.join(STAGE);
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
    File::open(dir)?.sync_all()
}

fn bind(dir: &Path) -> io::Result<()> {
    fs::rename(dir.join(STAGE), dir.join(MARKER))?;
    File::open(dir)?.sync_all()
}

pub(crate) fn publish(dir: &Path, journal: &Journal) -> io::Result<()> {
    stage(dir, journal)?;
    bind(dir)
}

/// The folder is bound, and the database in use is not the one it is bound to.
pub(crate) fn foreign() -> Failure {
    Failure::new(
        Exit::Session,
        "cannot open PostgreSQL engine storage; check the local server and folder binding. If this folder was used with another server, set PSYCHE_SEAT_POSTGRES to it",
    )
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
    /// Why the folder stays in files although nobody chose that. An open conversation
    /// shows it, since a full screen or a messenger hides what goes to stderr.
    pub notice: Option<String>,
}

/// Open the storage that `value` names. Without one it is PostgreSQL wherever Psyche
/// can run it, and a folder that is still in files moves there. As long as it has
/// not, a database that does not start leaves it as it was. A command without a
/// conversation has only stderr for the notice.
pub(crate) async fn select_for_chat(
    dir: &Path,
    value: Option<&OsStr>,
    hidden: &mut Vec<String>,
) -> Result<Selected, Failure> {
    let mut selected = select_with_notice(dir, value, hidden).await?;
    if let Some(notice) = selected.notice.take() {
        eprintln!("psyche: {notice}");
    }
    Ok(selected)
}

/// The same for a caller that shows [`Selected::notice`] itself.
pub(crate) async fn select_with_notice(
    dir: &Path,
    value: Option<&OsStr>,
    hidden: &mut Vec<String>,
) -> Result<Selected, Failure> {
    let chosen = match value {
        Some(value) if !database::files_asked()? => return postgres(dir, value, hidden).await,
        _ => database::chosen()?,
    };
    let Some(chosen) = chosen else {
        // Said once, when the folder begins.
        let begins =
            !database::files_asked()? && !connected(dir) && !dir.join("engines.json").exists();
        let mut selected = files(dir).await?;
        selected.notice = begins.then(|| NO_PROGRAMS.into());
        return Ok(selected);
    };
    match postgres(dir, &chosen, hidden).await {
        Err(Failure(_, cause)) if !connected(dir) => {
            let mut selected = files(dir).await?;
            selected.notice = Some(format!(
                "PostgreSQL cannot be used now ({cause}). This folder stays in files and moves at a later start."
            ));
            Ok(selected)
        }
        result => result,
    }
}

const NO_PROGRAMS: &str = "This installation has no PostgreSQL, so conversations and memory stay in files. They move into the database once it has: see \"Engine storage\" in the README.";

/// Storage for a folder that is thrown away with its work, so it needs no database.
pub(crate) async fn select_scratch(dir: &Path) -> Result<Selected, Failure> {
    files(dir).await
}

/// Keep others from changing where the folder is while this one looks.
fn enter(dir: &Path) -> Result<(File, File), Failure> {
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
    Ok((sessions, gate))
}

async fn files(dir: &Path) -> Result<Selected, Failure> {
    recovery(false)?;
    let (sessions, gate) = enter(dir)?;
    let path = dir.join("engines.json");
    gate.try_lock_shared().map_err(unavailable)?;
    if binding(&dir.join(MARKER))?.is_some() {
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
    Ok(Selected {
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
        notice: None,
    })
}

/// The binding of the folder. Without one, the caller alone holds `gate` and binds it.
async fn claim(gate: &File, marker: &Path) -> Result<Option<Journal>, Failure> {
    let in_use = || {
        Failure::new(
            Exit::Session,
            "engine storage is in use; close other sessions first",
        )
    };
    let started = Instant::now();
    let mut shared = 0;
    loop {
        if let Some(saved) = binding(marker)? {
            return Ok(Some(saved));
        }
        match gate.try_lock() {
            Ok(()) => return binding(marker),
            Err(fs::TryLockError::WouldBlock) => {}
            Err(fs::TryLockError::Error(error)) => return Err(unavailable(error)),
        }
        // A session on the file shares the lock for as long as it is open. Another
        // start that binds the folder shares it with nobody and is soon done. Ask
        // again, because a start that looks like this one shares it for a moment.
        if gate.try_lock_shared().is_ok() {
            gate.unlock().map_err(unavailable)?;
            shared += 1;
        } else {
            shared = 0;
        }
        if shared == 3 || started.elapsed() > BINDING {
            return Err(in_use());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// How long a start waits for another one that moves the folder.
const BINDING: Duration = Duration::from_secs(120);

async fn open_journal(
    config: &Config,
    binding: Option<Journal>,
    ledger: Option<&str>,
) -> Result<PostgresSeat, Failure> {
    let opening = PostgresSeat::open_journal_with_recovery(config.clone(), binding, ledger);
    let opened = tokio::time::timeout(Duration::from_secs(8), opening)
        .await
        .map_err(|_| Failure::new(Exit::Session, "engine storage connection timed out"))?;
    match opened {
        Ok(seat) => Ok(seat),
        Err(_) => Err(database::full(config).await.unwrap_or_else(foreign)),
    }
}

async fn postgres(
    dir: &Path,
    value: &OsStr,
    hidden: &mut Vec<String>,
) -> Result<Selected, Failure> {
    let managed = if value == database::MANAGED {
        Some(database::lease(database::server()?).await?)
    } else {
        None
    };
    let (address, lease) = managed.unzip();
    let lease = lease.map(|held| Arc::new(held) as Lease);
    let value = address.as_deref().map_or(value, OsStr::new);
    let (config, secrets) = value
        .to_str()
        .and_then(|text| local_config(text).ok())
        .ok_or_else(|| Failure::new(Exit::Config, INVALID))?;
    let collects = crate::live::switch_or(crate::corpus::SETTING, true)?;
    let ledger = recovery(true)?;
    let (sessions, gate) = enter(dir)?;
    // The address of the managed server is no secret, only a private folder.
    let secrets = if lease.is_some() { vec![] } else { secrets };
    hidden.extend(
        secrets
            .into_iter()
            .filter(|secret| value == OsStr::new(secret) || crate::config::mask_credential(secret)),
    );
    // Only first publication requires exclusivity. A live file handle can
    // start writing at any moment, even if its snapshot is currently empty.
    let saved = claim(&gate, &dir.join(MARKER)).await?;
    let ledger_id = ledger.as_ref().map(|log| log.id().to_string());
    let ledger_id = ledger_id.as_deref();
    let fresh = saved.is_none();
    // A start that ended before it bound the folder left its seat to this one.
    let begun = binding(&dir.join(STAGE)).ok().flatten();
    let begun = match begun.filter(|_| fresh) {
        Some(begun) => open_journal(&config, Some(begun), ledger_id).await.ok(),
        None => None,
    };
    let seat = match begun {
        Some(seat) => seat,
        None => open_journal(&config, saved, ledger_id).await?,
    };
    let journal = seat.journal().ok_or_else(|| unavailable(()))?;
    let policy = ledger.as_ref().map(|log| -> Arc<dyn RuleLog> {
        Arc::new(PolicyLog {
            ledger: log.clone(),
            seat: journal.id.clone(),
        })
    });
    if fresh {
        stage(dir, journal).map_err(unavailable)?;
        let moved = moving::engines(dir, &seat).await?;
        bind(dir).map_err(unavailable)?;
        if let Some(records) = moved {
            eprintln!(
                "psyche: moved {records} engine records into PostgreSQL. Their file stays with the ending .imported"
            );
        }
    }
    moving::put_away(dir).map_err(unavailable)?;
    super::folders::note(dir, &journal.id);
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
    let library =
        crate::files::originals(config.clone(), &journal.id, files, dir, scheduled).await?;
    let (folder, name, address, held) = (
        dir.to_owned(),
        journal.id.clone(),
        config.clone(),
        lease.clone(),
    );
    let opening =
        tokio::task::spawn_blocking(move || crate::journals::bound(address, &name, &folder, held));
    let db = opening.await.map_err(unavailable)??;
    // Everyone's, not only those of the person who is here: a backup of a bound
    // folder looks for them in the database.
    let sent = deliveries(true)?;
    if let Err(cause) = book::move_all(dir, &config, &journal.id, sent.as_ref()).await {
        eprintln!(
            "psyche: promised reports or scenarios are still in their files, so there is no backup until the next start moves them ({cause})"
        );
    }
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
        notice: None,
    })
}

#[cfg(test)]
mod tests;
