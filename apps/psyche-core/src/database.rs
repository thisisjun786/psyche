// SPDX-License-Identifier: AGPL-3.0-only
//! Which PostgreSQL this installation uses. The one setting names either the
//! managed server or a server that a person runs, so neither can stand in for
//! the other. Without it, the managed server is used wherever its programs are
//! installed. Only without them, or on request, does a folder stay in files.
use crate::{cli::Exit, config, program::Failure};
use psys_ledger_pg::local_config;
use psys_storage::server::{Error, FULL, Lease, Server, is_full};
use std::{
    env,
    ffi::OsString,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};
use tokio_postgres::Config;

pub const SETTING: &str = "PSYCHE_SEAT_POSTGRES";
/// The value of [`SETTING`] that selects the server Psyche runs itself.
pub const MANAGED: &str = "managed";
/// Keeps folders in files, without any database, if its value is [`FILE`].
pub const STORAGE: &str = "PSYCHE_SEAT_STORAGE";
pub const FILE: &str = "file";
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

/// How a person gets the managed server, or another one.
pub const WAYS: &str = "do one of these:
  - Install Psyche from an archive that includes PostgreSQL.
  - Install PostgreSQL 18 and pgvector with Homebrew, or postgresql-18 and
    postgresql-18-pgvector on Linux.
  - Set PSYCHE_POSTGRES_PROGRAMS to a folder with bin/postgres, bin/initdb and bin/pg_ctl.
  - Set PSYCHE_SEAT_POSTGRES to the address of a PostgreSQL server that runs on this computer.";

/// Why the managed server does not run. Missing programs are the person's to add.
pub fn unavailable(error: &Error) -> Failure {
    let Error::Programs(folder) = error else {
        return failed(error);
    };
    Failure::new(
        Exit::Config,
        format!(
            "this needs PostgreSQL, and its programs are not in {}.\nTo use it, {WAYS}",
            folder.display()
        ),
    )
}

/// The same when nothing was started, because its programs are not installed.
///
/// # Errors
/// Fails if nothing says where they belong.
pub fn missing() -> Result<Failure, Failure> {
    let folder = programs(&env::current_exe()?)?;
    Ok(unavailable(&Error::Programs(folder)))
}

/// Whether the usual folder of conversations already lives in a database, which
/// it then needs.
///
/// # Errors
/// Fails without a home folder.
pub fn bound() -> Result<bool, Failure> {
    let home = config::home().map_err(|cause| Failure::new(Exit::Config, cause))?;
    Ok(crate::seat::connected(&home.join("sessions")))
}

/// Where Homebrew and the packages of Debian and Ubuntu install PostgreSQL 18, each
/// with the folder that its extensions go to.
const STANDARD: &[(&str, &str)] = if cfg!(target_os = "macos") {
    &[
        (
            "/opt/homebrew/opt/postgresql@18",
            "/opt/homebrew/share/postgresql@18/extension",
        ),
        (
            "/usr/local/opt/postgresql@18",
            "/usr/local/share/postgresql@18/extension",
        ),
    ]
} else {
    &[(
        "/usr/lib/postgresql/18",
        "/usr/share/postgresql/18/extension",
    )]
};

/// Whether this PostgreSQL can hold what Psyche keeps. Without pgvector its
/// migrations fail, so such an installation is no better than none.
fn complete(folder: &Path, extensions: &Path) -> bool {
    let file = |path: PathBuf| path.is_file();
    ["postgres", "initdb", "pg_ctl"]
        .iter()
        .all(|name| file(folder.join("bin").join(name)))
        && ["vector", "btree_gist"]
            .iter()
            .all(|name| file(extensions.join(format!("{name}.control"))))
}

/// The folder of the managed server's programs. A setting names it. Otherwise it is
/// `postgres` next to the installed executable or, if nothing is there, a
/// PostgreSQL 18 in its usual place. An empty setting leaves that one out.
/// Programs that happen to be on PATH are never used.
pub fn programs(installed: &Path) -> Result<PathBuf, Failure> {
    found(installed, env::var_os(PROGRAMS), STANDARD)
}

fn found(
    installed: &Path,
    named: Option<OsString>,
    standard: &[(&str, &str)],
) -> Result<PathBuf, Failure> {
    let search = named.is_none();
    if let Some(path) = named.filter(|path| !path.is_empty()) {
        return Ok(path.into());
    }
    let beside = installed
        .parent()
        .ok_or_else(|| Failure::new(Exit::Config, format!("set {PROGRAMS}")))?
        .join("postgres");
    let usual = standard
        .iter()
        .map(|(folder, extensions)| (Path::new(folder), Path::new(extensions)))
        .find(|(folder, extensions)| complete(folder, extensions))
        .filter(|_| search && !beside.join("bin/initdb").is_file());
    Ok(usual.map_or(beside, |(folder, _)| folder.into()))
}

/// Whether the person asked for files instead of a database.
///
/// # Errors
/// Fails on another value, and if a database is named as well.
pub fn files_asked() -> Result<bool, Failure> {
    let wrong = |cause: &str| Err(Failure::new(Exit::Config, cause));
    match env::var_os(STORAGE).filter(|value| !value.is_empty()) {
        None => Ok(false),
        Some(value) if value != FILE => wrong(
            "PSYCHE_SEAT_STORAGE can only be \"file\"; PSYCHE_SEAT_POSTGRES selects a database",
        ),
        Some(_) if env::var_os(SETTING).is_some() => wrong(
            "PSYCHE_SEAT_STORAGE=file and PSYCHE_SEAT_POSTGRES contradict each other; unset one",
        ),
        Some(_) => Ok(true),
    }
}

/// The value of [`SETTING`], or what holds without one: the managed server, if its
/// programs are installed. `None` leaves files.
///
/// # Errors
/// Fails if the settings contradict each other.
pub fn chosen() -> Result<Option<OsString>, Failure> {
    if files_asked()? {
        return Ok(None);
    }
    // A unit test must never start the database of whoever runs it.
    let installed = || !cfg!(test) && server().is_ok_and(|server| server.installed());
    Ok(env::var_os(SETTING).or_else(|| installed().then(|| MANAGED.into())))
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

/// Why an open database could not be used, if that is because all its connections are
/// taken. The adapters do not say, as their errors only carry what is safe to show.
pub(crate) async fn full(config: &Config) -> Option<Failure> {
    let refused = config.connect(tokio_postgres::NoTls).await.err()?;
    is_full(&refused).then(|| Failure::new(Exit::Session, FULL))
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

    #[test]
    fn a_usual_postgresql_is_used_only_if_it_is_complete_and_nothing_is_named() {
        let root = tempfile::tempdir().unwrap();
        let put = |path: &str| {
            let path = root.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "").unwrap();
        };
        let text = |path: &str| root.path().join(path).to_str().unwrap().to_owned();
        let installed = root.path().join("app/psyche");
        let beside = root.path().join("app/postgres");
        let usual = root.path().join("18");
        let (folder, extensions) = (text("18"), text("share"));
        let absent = text("absent");
        let standard = [(&*absent, &*absent), (&*folder, &*extensions)];
        let programs = |named: Option<&str>| {
            let found = found(&installed, named.map(Into::into), &standard);
            found.unwrap_or_else(|failure| panic!("{}", failure.1))
        };
        for file in [
            "18/bin/postgres",
            "18/bin/initdb",
            "18/bin/pg_ctl",
            "share/btree_gist.control",
            "share/vector.control",
        ] {
            assert_eq!(programs(None), beside, "before {file}");
            put(file);
        }
        assert_eq!(programs(None), usual);
        assert_eq!(programs(Some("")), beside);
        assert_eq!(programs(Some("/named")), Path::new("/named"));
        // What came with this version goes first.
        put("app/postgres/bin/initdb");
        assert_eq!(programs(None), beside);
    }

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
