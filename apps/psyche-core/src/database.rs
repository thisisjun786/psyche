// SPDX-License-Identifier: AGPL-3.0-only
//! Which PostgreSQL this installation uses. The one setting names either the
//! managed server or a server that a person runs, so neither can stand in for
//! the other. Without it, engine storage stays in a file.
use crate::{cli::Exit, config, program::Failure};
use psys_ledger_pg::local_config;
use psys_storage::server::{Error, Lease, Server};
use std::{
    env,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};
use tokio_postgres::Config;

pub const SETTING: &str = "PSYCHE_SEAT_POSTGRES";
/// The value of [`SETTING`] that selects the server Psyche runs itself.
pub const MANAGED: &str = "managed";
pub const INVALID: &str =
    "PSYCHE_SEAT_POSTGRES must be \"managed\" or specify a running local PostgreSQL server";
pub const PROGRAMS: &str = "PSYCHE_POSTGRES_PROGRAMS";
const NAME: &str = "psyche";

/// An address and, for the managed server, the hold that keeps it running.
pub struct Database {
    address: String,
    _lease: Option<Held>,
}

type Slot = Arc<Mutex<Option<Lease>>>;

/// Every lease of this process that is still out.
static HELD: Mutex<Vec<Slot>> = Mutex::new(Vec::new());

/// A lease that [`release`] can take back from whoever still holds it.
pub(crate) struct Held(Slot);

impl Held {
    fn new(lease: Lease) -> Self {
        let slot = Arc::new(Mutex::new(Some(lease)));
        let mut held = HELD.lock().unwrap_or_else(PoisonError::into_inner);
        held.retain(|slot| Arc::strong_count(slot) > 1);
        held.push(slot.clone());
        Self(slot)
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        end(&self.0);
    }
}

// The slot stays locked while the server stops, so `release` waits for a stop
// that another thread has begun.
fn end(slot: &Slot) {
    let mut lease = slot.lock().unwrap_or_else(PoisonError::into_inner);
    drop(lease.take());
}

/// Give up every lease. Call this last, right before the process exits. A
/// thread that outlives the conversation can still hold the engine seat, and
/// an exit would end that thread before it could stop the server.
pub fn release() {
    let held = std::mem::take(&mut *HELD.lock().unwrap_or_else(PoisonError::into_inner));
    held.iter().for_each(end);
}

fn failed(error: impl std::fmt::Display) -> Failure {
    Failure::new(Exit::Session, format!("managed database: {error}"))
}

/// Why the managed server does not run. Missing programs are the person's to add.
pub fn unavailable(error: &Error) -> Failure {
    let Error::Programs(folder) = error else {
        return failed(error);
    };
    Failure::new(
        Exit::Config,
        format!(
            "this needs PostgreSQL, and its programs are not in {}.\n\
             Do one of these:\n  \
             - Install Psyche from an archive that includes PostgreSQL.\n  \
             - Set {PROGRAMS} to a folder with bin/postgres, bin/initdb and bin/pg_ctl.\n  \
             - Set {SETTING} to the address of a PostgreSQL server that runs on this computer.",
            folder.display()
        ),
    )
}

/// The folder of the managed server's programs. It is `postgres` next to the
/// installed executable unless a setting names another one. Programs that
/// happen to be on PATH are never used.
pub fn programs(installed: &Path) -> Result<PathBuf, Failure> {
    match env::var_os(PROGRAMS).filter(|path| !path.is_empty()) {
        Some(path) => Ok(path.into()),
        None => Ok(installed
            .parent()
            .ok_or_else(|| Failure::new(Exit::Config, format!("set {PROGRAMS}")))?
            .join("postgres")),
    }
}

/// The managed server of this installation, running or not.
pub fn server() -> Result<Server, Failure> {
    server_of(&env::current_exe()?)
}

/// The same for the installation of another executable than this one.
pub fn server_of(installed: &Path) -> Result<Server, Failure> {
    let config = |cause: String| Failure::new(Exit::Config, cause);
    let programs = programs(installed)?;
    let home = config::home().map_err(|cause| config(cause.into()))?;
    let root = std::path::absolute(home)?.join("postgres");
    Server::new(&programs, &root).map_err(|error| config(error.to_string()))
}

/// Start the managed server if needed. Returns its address and the lease.
pub(crate) async fn lease(server: Server) -> Result<(String, Held), Failure> {
    let first = !server.exists();
    let starting = server.clone();
    if first && server.installed() {
        eprintln!("psyche: preparing the database for first use");
    }
    let lease = tokio::task::spawn_blocking(move || starting.lease())
        .await
        .map_err(failed)?
        .map_err(|error| unavailable(&error))?;
    server.create(NAME).await.map_err(failed)?;
    Ok((server.connection(NAME), Held::new(lease)))
}

impl Database {
    /// Open the database selected by `setting`, without a fallback.
    pub async fn open(setting: &str) -> Result<Self, Failure> {
        Self::open_for(setting, &env::current_exe()?).await
    }

    /// The same for the installation of another executable than this one.
    pub async fn open_for(setting: &str, installed: &Path) -> Result<Self, Failure> {
        if setting == MANAGED {
            let (address, lease) = lease(server_of(installed)?).await?;
            return Ok(Self {
                address,
                _lease: Some(lease),
            });
        }
        local_config(setting).map_err(|_| Failure::new(Exit::Config, INVALID))?;
        Ok(Self {
            address: setting.to_owned(),
            _lease: None,
        })
    }

    /// May contain a password. Never print or log it.
    pub fn address(&self) -> &str {
        &self.address
    }

    /// The address of another database on the same server. The last name wins
    /// in both forms of a connection string.
    pub fn beside(&self, name: &str) -> String {
        let address = &self.address;
        // A password can contain any of these separators.
        let Some(url) = address
            .strip_prefix("postgres://")
            .or_else(|| address.strip_prefix("postgresql://"))
        else {
            let name = name.replace('\\', "\\\\").replace('\'', "\\'");
            return format!("{address} dbname='{name}'");
        };
        let place = url.split_once('@').map_or(url, |(_, place)| place);
        let mark = if place.contains('?') { '&' } else { '?' };
        let mut url = format!("{address}{mark}dbname=");
        for byte in name.bytes() {
            if byte.is_ascii_alphanumeric() || byte == b'_' {
                url.push(byte.into());
            } else {
                url.push_str(&format!("%{byte:02X}"));
            }
        }
        url
    }

    pub fn config(address: &str) -> Result<Config, Failure> {
        let (mut config, _) =
            local_config(address).map_err(|_| Failure::new(Exit::Config, INVALID))?;
        config.connect_timeout(std::time::Duration::from_secs(8));
        Ok(config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_neighbour_keeps_everything_but_the_name() {
        for (address, password) in [
            ("host=/tmp user=owner dbname=live password='a b'", "a b"),
            ("host=/tmp user=owner password='a://b?c'", "a://b?c"),
            ("postgres://owner:a%20b@localhost/live", "a b"),
            ("postgresql://owner:a?b@localhost", "a?b"),
            (
                "postgres://owner:a%20b@localhost/live?connect_timeout=3",
                "a b",
            ),
        ] {
            let database = Database::open(address).await.unwrap();
            for name in ["other_1", r"it's \ 100% a&b=c 서울"] {
                let config = Database::config(&database.beside(name)).unwrap();
                assert_eq!(config.get_dbname(), Some(name));
                assert_eq!(config.get_user(), Some("owner"));
                assert_eq!(config.get_password(), Some(password.as_bytes()));
            }
        }
    }

    #[tokio::test]
    #[ignore = "requires PSYCHE_POSTGRES_PROGRAMS, the unpacked PostgreSQL archive"]
    async fn the_server_stops_even_if_a_thread_still_holds_the_seat_at_exit() {
        let root = tempfile::tempdir().unwrap();
        let programs = PathBuf::from(env::var_os(PROGRAMS).unwrap());
        let server = Server::new(&programs, &root.path().join("postgres")).unwrap();
        let (_, held) = lease(server.clone()).await.unwrap();
        let (end, wait) = std::sync::mpsc::channel::<()>();
        let thread = std::thread::spawn(move || {
            let _held = held;
            let _ = wait.recv();
        });
        assert!(server.ready().unwrap());
        release();
        assert!(!server.ready().unwrap(), "left the database running");
        drop(end);
        thread.join().unwrap();
    }

    #[tokio::test]
    async fn only_the_exact_word_selects_the_managed_server() {
        for value in [
            "",
            "Managed",
            "managed ",
            "managed:other",
            "host=remote.example",
        ] {
            let error = Database::open(value).await.err().unwrap();
            assert_eq!(error.1, INVALID);
        }
    }
}
