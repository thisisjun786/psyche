// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use super::{AppSeat, FileSeat, PostgresSeat, allows};
use crate::{cli::Exit, database, program::Failure};
use psyche_seat_pg::{Journal, local_config};
use psyche_storage::recovery::{Checkpoint, Ledger};
use std::{
    env,
    ffi::OsStr,
    fs::{self, File},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::Path,
    sync::Arc,
    time::Duration,
};

const MARKER: &str = "engines.postgres";
const INVALID: &str = database::INVALID;

fn unavailable(_: impl Sized) -> Failure {
    Failure::new(Exit::Session, "cannot open engine storage for this folder")
}

// The trusted host retains both values outside the backup. Never infer a
// checkpoint from the restored files or initialize a missing ledger here.
fn recovery(postgres: bool) -> Result<Option<Ledger>, Failure> {
    let invalid = || {
        Failure::new(
            Exit::Config,
            "PostgreSQL recovery requires PSYCHE_SEAT_POSTGRES, an absolute PSYCHE_RECOVERY_DIR and PSYCHE_RECOVERY_CHECKPOINT (UUID:SHA256)",
        )
    };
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

fn binding(path: &Path) -> Result<Option<Journal>, Failure> {
    match path.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Ok(metadata) if metadata.is_file() => {}
        _ => return Err(unavailable(())),
    }
    let bytes = fs::read(path).map_err(unavailable)?;
    let [id, token]: [String; 2] = serde_json::from_slice(&bytes).map_err(unavailable)?;
    Ok(Some(Journal { id, token }))
}

fn publish(dir: &Path, journal: &Journal) -> io::Result<()> {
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
) -> Result<Arc<dyn AppSeat>, Failure> {
    let managed = match value {
        Some(value) if value == database::MANAGED => {
            let server = database::server()?;
            Some(database::lease(server).await?)
        }
        _ => None,
    };
    let (address, lease) = managed.unzip();
    let value = address.as_deref().map(OsStr::new).or(value);
    let config = value
        .map(|value| {
            value
                .to_str()
                .and_then(|text| local_config(text).ok())
                .ok_or_else(|| Failure::new(Exit::Config, INVALID))
        })
        .transpose()?;
    let ledger = recovery(config.is_some())?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(unavailable)?;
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
        let mut opening = tokio::task::spawn_blocking(move || FileSeat::open(path));
        let result = tokio::select! {
            result = &mut opening => result,
            () = tokio::time::sleep(Duration::from_millis(250)) => {
                eprintln!("psyche: waiting for engine storage (a write or withdrawal may be running)");
                opening.await
            }
        };
        let file = result.map_err(unavailable)?.map_err(|error| {
            if error.0 == FileSeat::LOCK_TIMEOUT {
                Failure::new(Exit::Session, FileSeat::LOCK_TIMEOUT)
            } else {
                unavailable(error)
            }
        })?;
        // Keep the shared lock until the last consumer drops the file seat.
        return Ok(Arc::new(file.with_kind_policy(
            move |engine, owner, kind| {
                let _guard = &gate;
                allows(engine, owner, kind)
            },
        )));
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
    let seat = tokio::time::timeout(
        Duration::from_secs(8),
        PostgresSeat::open_journal(config, saved),
    )
    .await
    .map_err(|_| Failure::new(Exit::Session, "engine storage connection timed out"))?
    .map_err(|_| {
        Failure::new(
            Exit::Session,
            "cannot open PostgreSQL engine storage; check the local server and folder binding",
        )
    })?;
    // An enrolled seat refuses withdrawal without a log, including when
    // both host settings were omitted. The seat checks enrollment under lock.
    let seat = match ledger {
        Some(log) => seat.with_withdrawal_log(move |id, seat, root| log.withdraw(id, seat, root)),
        None => seat,
    };
    if fresh {
        // A crash before publication can leave only an unused, empty seat.
        publish(dir, seat.journal().ok_or_else(|| unavailable(()))?).map_err(unavailable)?;
    }
    Ok(Arc::new(seat.with_kind_policy(
        move |engine, owner, kind| {
            let _running = &lease;
            allows(engine, owner, kind)
        },
    )))
}

#[cfg(test)]
mod tests;
