// SPDX-License-Identifier: AGPL-3.0-only
//! Runs the PostgreSQL that comes with storage, for one private folder.
//!
//! The folder holds the database (`data`), the socket (`run`), the log and two
//! lock files. `control` serializes every start and stop. `users` is held
//! shared by each [`Lease`], so the last one to leave can stop the server.
//! The kernel releases both when a process dies.
use std::{
    fs::{self, File, Permissions, TryLockError},
    io,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};
use tokio_postgres::NoTls;

const WAIT: Duration = Duration::from_secs(60);
const POLL: Duration = Duration::from_millis(50);
const OWNER: &str = "psyche";
/// Characters that `initdb` and `pg_ctl` would pass on to a shell, and the
/// comma that separates socket folders.
const UNSAFE: [char; 5] = ['$', '`', '"', '\\', ','];
/// The shorter limit is that of macOS. It includes the closing zero byte.
const SOCKET_LIMIT: usize = 104;
const SOCKET_NAME: &str = "/.s.PGSQL.5432";
/// One open conversation takes about ten connections, and PostgreSQL's own limit of
/// 100 ended at the tenth. An unused place only costs a little shared memory.
const CONNECTIONS: u32 = 1000;

type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("no PostgreSQL programs in {0}")]
    Programs(PathBuf),
    #[error("cannot use {0} for PostgreSQL: {1}")]
    Folder(PathBuf, &'static str),
    #[error("the database is in use; close other sessions first")]
    InUse,
    #[error("another start or stop of the database is still running")]
    Busy,
    #[error("the data folder needs PostgreSQL {data}, but the programs are version {programs}")]
    Version { data: String, programs: String },
    #[error("PostgreSQL is still starting or stopping; try again (log: {0})")]
    Slow(PathBuf),
    #[error("PostgreSQL {action} failed: {cause}")]
    Failed { action: &'static str, cause: String },
    #[error("{FULL}")]
    Full,
    #[error("cannot create the database")]
    Database(#[source] tokio_postgres::Error),
    #[error("{0}: {1}")]
    Io(PathBuf, io::Error),
}

/// What a person can do when PostgreSQL takes no more connections.
pub const FULL: &str = "PostgreSQL has no free connection left; close a conversation that is open \
    elsewhere and try again. If you run the server yourself, you can raise its max_connections";

/// Whether PostgreSQL refused this because every connection is taken.
#[must_use]
pub fn is_full(error: &tokio_postgres::Error) -> bool {
    error.code() == Some(&tokio_postgres::error::SqlState::TOO_MANY_CONNECTIONS)
}

impl From<tokio_postgres::Error> for Error {
    fn from(error: tokio_postgres::Error) -> Self {
        if is_full(&error) {
            return Self::Full;
        }
        Self::Database(error)
    }
}

fn at(path: &Path) -> impl Fn(io::Error) -> Error {
    move |error| Error::Io(path.to_owned(), error)
}

/// One server for one folder. Creating this value changes nothing on disk.
#[derive(Clone, Debug)]
pub struct Server {
    programs: PathBuf,
    root: PathBuf,
}

/// Keeps the server running. The last lease stops it, unless [`Server::start`]
/// asked for it to stay.
#[derive(Debug)]
pub struct Lease {
    server: Server,
    users: File,
}

struct Postmaster {
    /// Process ID and start time, which together name one run of the server.
    run: String,
    ready: bool,
}

impl Server {
    /// `programs` is the unpacked archive, with `bin` inside. `root` is a
    /// private folder for this server alone.
    pub fn new(programs: &Path, root: &Path) -> Result<Self> {
        for path in [programs, root] {
            if !path.is_absolute() {
                return Err(Error::Folder(path.into(), "the path must be absolute"));
            }
            if !path
                .to_str()
                .is_some_and(|s| !s.contains(UNSAFE) && !s.contains(char::is_control))
            {
                return Err(Error::Folder(
                    path.into(),
                    "the path contains a character that PostgreSQL cannot take",
                ));
            }
        }
        let server = Self {
            programs: programs.into(),
            root: root.into(),
        };
        if server.socket().as_os_str().len() + SOCKET_NAME.len() >= SOCKET_LIMIT {
            return Err(Error::Folder(
                root.into(),
                "the path is too long for a socket",
            ));
        }
        Ok(server)
    }

    fn data(&self) -> PathBuf {
        self.root.join("data")
    }

    fn socket(&self) -> PathBuf {
        self.root.join("run")
    }

    pub fn log(&self) -> PathBuf {
        self.root.join("server.log")
    }

    /// Whether the folder of the programs has them.
    pub fn installed(&self) -> bool {
        self.program("initdb").is_ok()
    }

    /// Whether a database was ever created here.
    pub fn exists(&self) -> bool {
        self.data().exists()
    }

    /// Whether the server accepts connections now.
    pub fn ready(&self) -> Result<bool> {
        Ok(self.postmaster()?.is_some_and(|found| found.ready))
    }

    /// Start the server if needed and leave it running until [`Server::stop`].
    pub fn start(&self) -> Result<()> {
        let _control = self.control()?;
        let run = self.ensure()?;
        let keep = self.root.join("keep");
        fs::write(&keep, run).map_err(at(&keep))
    }

    /// Start the server if needed and hold it until the lease is dropped.
    pub fn lease(&self) -> Result<Lease> {
        let _control = self.control()?;
        self.ensure()?;
        let users = self.lock_file("users")?;
        // Only a holder of `control` ever locks this file exclusively.
        users.lock_shared().map_err(at(&self.root))?;
        Ok(Lease {
            server: self.clone(),
            users,
        })
    }

    /// Finish open transactions' rollback, write everything to disk and exit.
    /// Returns false if the server was not running. Refuses while leased.
    pub fn stop(&self) -> Result<bool> {
        if !self.root.exists() {
            return Ok(false);
        }
        let _control = self.control()?;
        let users = self.lock_file("users")?;
        match users.try_lock() {
            Ok(()) => self.halt(),
            Err(TryLockError::WouldBlock) => Err(Error::InUse),
            Err(TryLockError::Error(error)) => Err(at(&self.root)(error)),
        }
    }

    /// Connection settings for a database on this server. They hold no secret.
    pub fn connection(&self, database: &str) -> String {
        let quote = |s: &str| s.replace('\\', "\\\\").replace('\'', "\\'");
        format!(
            "host='{}' port=5432 user={OWNER} dbname='{}'",
            quote(&self.socket().to_string_lossy()),
            quote(database)
        )
    }

    /// Create a database on the running server unless it is there already.
    pub async fn create(&self, database: &str) -> Result<()> {
        let (client, driver) = tokio_postgres::connect(&self.connection("postgres"), NoTls).await?;
        let driver = tokio::spawn(driver);
        let found = client
            .query_opt("SELECT FROM pg_database WHERE datname=$1", &[&database])
            .await?;
        if found.is_none() {
            let name = database.replace('"', "\"\"");
            match client
                .batch_execute(&format!("CREATE DATABASE \"{name}\""))
                .await
            {
                // Another process created it after the lookup. The unique
                // index reports a truly simultaneous attempt.
                Err(error)
                    if error.code().is_some_and(|code| {
                        use tokio_postgres::error::SqlState;
                        [SqlState::DUPLICATE_DATABASE, SqlState::UNIQUE_VIOLATION].contains(code)
                    }) => {}
                result => result?,
            }
        }
        drop(client);
        let _ = driver.await;
        Ok(())
    }

    fn lock_file(&self, name: &str) -> Result<File> {
        let path = self.root.join(name);
        File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&path)
            .map_err(at(&path))
    }

    fn control(&self) -> Result<File> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.root)
            .map_err(at(&self.root))?;
        let file = self.lock_file("control")?;
        let deadline = Instant::now() + WAIT;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(file),
                Err(TryLockError::WouldBlock) if Instant::now() < deadline => sleep(POLL),
                Err(TryLockError::WouldBlock) => return Err(Error::Busy),
                Err(TryLockError::Error(error)) => return Err(at(&self.root)(error)),
            }
        }
    }

    fn program(&self, name: &str) -> Result<Command> {
        let path = self.programs.join("bin").join(name);
        if !path.is_file() {
            return Err(Error::Programs(self.programs.clone()));
        }
        let mut command = Command::new(path);
        // The server outlives this process and must not inherit its keys.
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("LC_ALL", CHARACTERS)
            .env("LC_MESSAGES", "C")
            .stdin(Stdio::null());
        Ok(command)
    }

    fn run(&self, name: &str, args: &[&str], paths: &[(&str, &Path)]) -> Result<Output> {
        let mut command = self.program(name)?;
        command.args(args);
        for (flag, path) in paths {
            command.arg(flag).arg(path);
        }
        command
            .stdout(Stdio::null())
            .output()
            .map_err(at(&self.programs))
    }

    /// The server that owns the data folder now. After a crash or a reboot the
    /// recorded process ID can belong to an unrelated program, which must be
    /// neither waited for nor signalled.
    fn postmaster(&self) -> Result<Option<Postmaster>> {
        let path = self.data().join("postmaster.pid");
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(at(&path)(error)),
        };
        let lines: Vec<_> = text.lines().map(str::trim).collect();
        let field = |index: usize| lines.get(index).copied().unwrap_or_default();
        let data = self.data().canonicalize().map_err(at(&self.data()))?;
        Ok(field(0)
            .parse()
            .is_ok_and(|pid: u32| serves(pid, &data))
            .then(|| Postmaster {
                run: format!("{} {}", field(0), field(2)),
                ready: field(7) == "ready",
            }))
    }

    /// The caller holds `control`. Returns the identity of the ready server.
    fn ensure(&self) -> Result<String> {
        self.initialize()?;
        let deadline = Instant::now() + WAIT;
        loop {
            match self.postmaster()? {
                Some(found) if found.ready => return Ok(found.run),
                Some(_) => {}
                None => self.launch(deadline)?,
            }
            if Instant::now() >= deadline {
                return Err(Error::Slow(self.log()));
            }
            sleep(POLL);
        }
    }

    fn initialize(&self) -> Result<()> {
        let data = self.data();
        if !data.exists() {
            // Only a finished cluster gets the final name.
            let stage = self.root.join("data.new");
            if stage.exists() {
                fs::remove_dir_all(&stage).map_err(at(&stage))?;
            }
            let output = self.run(
                "initdb",
                &[
                    "--username",
                    OWNER,
                    "--auth-local=trust",
                    "--auth-host=reject",
                    "--encoding=UTF8",
                    "--lc-collate=C",
                    &format!("--lc-ctype={CHARACTERS}"),
                    "--data-checksums",
                ],
                &[("-D", &stage)],
            )?;
            if !output.status.success() {
                let _ = fs::remove_dir_all(&stage);
                return Err(failed("initialization", &output.stderr));
            }
            fs::rename(&stage, &data).map_err(at(&data))?;
            File::open(&self.root)
                .and_then(|root| root.sync_all())
                .map_err(at(&self.root))?;
        }
        let path = data.join("PG_VERSION");
        let version = fs::read_to_string(&path).map_err(at(&path))?;
        let output = self
            .program("postgres")?
            .arg("--version")
            .output()
            .map_err(at(&self.programs))?;
        // "postgres (PostgreSQL) 18.7", sometimes followed by a packager's note.
        let text = String::from_utf8_lossy(&output.stdout);
        let programs = text
            .split_whitespace()
            .nth(2)
            .and_then(|full| full.split('.').next())
            .filter(|_| output.status.success())
            .ok_or_else(|| Error::Programs(self.programs.clone()))?;
        if version.trim() != programs {
            return Err(Error::Version {
                data: version.trim().into(),
                programs: programs.into(),
            });
        }
        Ok(())
    }

    fn launch(&self, deadline: Instant) -> Result<()> {
        // `postmaster` found no server behind this file. Backends that outlived
        // a killed server still hold its shared memory, whose key follows from
        // the data folder, so PostgreSQL refuses to start next to them.
        let stale = self.data().join("postmaster.pid");
        match fs::remove_file(&stale) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                return Err(at(&stale)(error));
            }
            _ => {}
        }
        // Anyone who can open the socket is the owner of every database.
        let socket = self.socket();
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&socket)
            .and_then(|()| fs::set_permissions(&socket, Permissions::from_mode(0o700)))
            .map_err(at(&socket))?;
        let log = self.log();
        if log.exists() {
            fs::rename(&log, self.root.join("server.log.old")).map_err(at(&log))?;
        }
        // The log must not collect words that a person later withdraws. Errors
        // quote them, so only messages about the server itself are kept.
        let options = format!(
            "-k \"{}\" -p 5432 -c listen_addresses= -c log_min_messages=log \
             -c log_min_error_statement=panic -c log_error_verbosity=terse -c log_statement=none \
             -c max_connections={CONNECTIONS}",
            socket.display()
        );
        let seconds = deadline
            .saturating_duration_since(Instant::now())
            .as_secs()
            .max(1)
            .to_string();
        let output = self.run(
            "pg_ctl",
            &["start", "-w", "-t", &seconds, "-o", &options],
            &[("-D", &self.data()), ("-l", &log)],
        )?;
        if output.status.success() {
            return Ok(());
        }
        if self.postmaster()?.is_some() {
            return Err(Error::Slow(log));
        }
        let text = fs::read(&log).unwrap_or_default();
        let text = String::from_utf8_lossy(&text);
        if text.contains("pre-existing shared memory block") && Instant::now() < deadline {
            return Ok(());
        }
        match text
            .lines()
            .rev()
            .find(|line| line.contains("FATAL") || line.contains("PANIC"))
        {
            Some(line) => Err(failed("start", line.as_bytes())),
            None => Err(failed("start", &output.stderr)),
        }
    }

    fn halt(&self) -> Result<bool> {
        let keep = self.root.join("keep");
        match fs::remove_file(&keep) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                return Err(at(&keep)(error));
            }
            _ => {}
        }
        if self.postmaster()?.is_none() {
            return Ok(false);
        }
        let output = self.run(
            "pg_ctl",
            &[
                "stop",
                "-m",
                "fast",
                "-w",
                "-t",
                &WAIT.as_secs().to_string(),
            ],
            &[("-D", &self.data())],
        )?;
        if self.postmaster()?.is_some() {
            return Err(Error::Slow(self.log()));
        }
        // A server that crashed meanwhile is stopped, but not cleanly.
        if !output.status.success() {
            return Err(failed("stop", &output.stderr));
        }
        Ok(true)
    }

    fn release(&self, users: &File) -> Result<()> {
        let control = self.control();
        // Unlock explicitly. A child being started by another thread can hold
        // a copy of this file for a moment.
        users.unlock().map_err(at(&self.root))?;
        let _control = control?;
        if users.try_lock().is_err() {
            return Ok(());
        }
        let kept = fs::read_to_string(self.root.join("keep")).ok();
        if kept.is_some() && kept == self.postmaster()?.map(|found| found.run) {
            return Ok(());
        }
        self.halt().map(drop)
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        // A server left running is found and stopped by the next last lease.
        let _ = self.server.release(&self.users);
    }
}

fn failed(action: &'static str, output: &[u8]) -> Error {
    let text = String::from_utf8_lossy(output);
    Error::Failed {
        action,
        cause: text
            .lines()
            .map(str::trim)
            .rfind(|line| !line.is_empty())
            .unwrap_or("no message")
            .into(),
    }
}

#[cfg(target_os = "macos")]
const CHARACTERS: &str = "en_US.UTF-8";
#[cfg(not(target_os = "macos"))]
const CHARACTERS: &str = "C.UTF-8";

/// Whether this process is the main PostgreSQL process of `data`. Its helpers
/// change their names to "postgres: role".
#[cfg(target_os = "linux")]
fn serves(pid: u32, data: &Path) -> bool {
    let process = Path::new("/proc").join(pid.to_string());
    fs::read_link(process.join("cwd")).is_ok_and(|folder| folder == data)
        && fs::read(process.join("cmdline")).is_ok_and(|line| {
            line.split(|byte| *byte == 0)
                .next()
                .is_some_and(|name| name == b"postgres" || name.ends_with(b"/postgres"))
        })
}

/// The same by the working folder that the kernel names. The text of a command line
/// cannot tell where a path with spaces and dashes ends, and `ps` rewrites letters
/// outside ASCII. A helper of `data` passes too, but none can have the ID of a main
/// process that it ran beside.
#[cfg(target_os = "macos")]
fn serves(pid: u32, data: &Path) -> bool {
    use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};
    let Ok(pid) = libc::c_int::try_from(pid) else {
        return false;
    };
    let mut program = [0_u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: the buffer is writable for the length given.
    let length =
        unsafe { libc::proc_pidpath(pid, program.as_mut_ptr().cast(), program.len() as u32) };
    let program = usize::try_from(length).ok().and_then(|n| program.get(..n));
    let named = program.is_some_and(|path| {
        Path::new(std::ffi::OsStr::from_bytes(path)).file_name() == Some("postgres".as_ref())
    });
    let size = size_of::<libc::proc_vnodepathinfo>() as libc::c_int;
    // SAFETY: the record is plain data, for which zero bytes are a valid value.
    let mut folders: libc::proc_vnodepathinfo = unsafe { std::mem::zeroed() };
    // SAFETY: `folders` is writable for the size given.
    let filled = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDVNODEPATHINFO,
            0,
            (&raw mut folders).cast(),
            size,
        )
    };
    let working = folders.pvi_cdir.vip_vi.vi_stat;
    named
        && filled == size
        && data
            .metadata()
            .is_ok_and(|data| data.dev() as u32 == working.vst_dev && data.ino() == working.vst_ino)
}
