// SPDX-License-Identifier: AGPL-3.0-only
//! Trusted local operator commands. Never start a model or a conversation.
use crate::{release::Release, service};
use psys::{
    cli::Exit,
    database::{self, Database, PROGRAMS},
    product,
    program::Failure,
};
use psys_ledger_pg::PostgresSeat;
use psys_storage::{
    forge::Forge,
    large_files::{LargeFiles, catalog::Catalog},
    recovery::{Backups, Error, Ledger, Plan, Role},
    server::{FULL, is_full},
};
use serde::Deserialize;
use std::{
    env,
    fs::{self, File},
    io::{self, Write},
    num::{NonZeroU64, NonZeroUsize},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    time::Duration,
};
use tokio_postgres::{Client, Config, NoTls};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const TARGET: &str = "PSYCHE_TARGET_POSTGRES";

/// A lock on a folder. A program being started can hold a copy of the open
/// folder for a moment, so dropping this releases the lock explicitly.
pub struct Held(File);

impl Held {
    pub fn new(folder: &Path, busy: &'static str) -> Result<Self> {
        let file = File::open(folder)?;
        file.try_lock().map_err(|_| busy)?;
        Ok(Self(file))
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    backups: PathBuf,
    pub state: PathBuf,
    ledger: PathBuf,
    pub data: PathBuf,
    sessions: Option<PathBuf>,
    interval_seconds: NonZeroU64,
    keep: NonZeroUsize,
    #[serde(default)]
    tables: Vec<(String, Role)>,
}

impl Settings {
    pub fn load(path: &Path) -> Result<Self> {
        let settings: Self = serde_json::from_slice(&fs::read(path)?).map_err(
            |_| "invalid PSYCHE_RECOVERY settings; check paths, tables, interval_seconds and keep",
        )?;
        let mut roots = vec![];
        for path in [&settings.backups, &settings.state, &settings.ledger] {
            let root = path.canonicalize()?;
            if !path.is_absolute()
                || !root.is_dir()
                || roots
                    .iter()
                    .any(|p: &PathBuf| root.starts_with(p) || p.starts_with(&root))
            {
                return Err(
                    "use separate absolute directories for backups, state and ledger".into(),
                );
            }
            roots.push(root);
        }
        if !settings.data.is_absolute() {
            return Err("data must be an absolute path".into());
        }
        if settings.data.try_exists()? {
            let data = settings.data.canonicalize()?;
            if !data.is_dir()
                || roots
                    .iter()
                    .any(|p| p.starts_with(&data) || data.starts_with(p))
            {
                return Err("keep live data separate from backups, state and ledger".into());
            }
        }
        if settings
            .sessions
            .as_ref()
            .is_some_and(|path| !path.is_absolute())
        {
            return Err("sessions must be an absolute path".into());
        }
        Ok(settings)
    }

    pub fn ledger(&self) -> Result<Ledger> {
        Ok(Ledger::open_tracked(
            &self.ledger,
            &self.state.join("checkpoint"),
        )?)
    }

    fn session_dir(&self) -> Result<PathBuf> {
        Ok(match &self.sessions {
            Some(path) => path.clone(),
            None => psys::config::home()?.join("sessions"),
        })
    }

    pub fn check_release_layout(&self, setting: &str) -> Result<()> {
        // Rollback switches data in a single rename. An external journal
        // would keep the newer conversations attached to the older database.
        if self.session_dir()? != self.data.join("sessions") {
            return Err("update and rollback require the sessions folder at data/sessions".into());
        }
        if setting != database::MANAGED {
            return Ok(());
        }
        // The same rename would take the managed database along, and the next start
        // would make an empty one in its place.
        let home = std::path::absolute(psys::config::home()?)?;
        let real = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_owned());
        let (data, server) = (real(&self.data), real(&home.join("postgres")));
        // A link to the database moves with the home as well.
        if real(&home).starts_with(&data) || server.starts_with(&data) || data.starts_with(&server)
        {
            return Err(format!(
                "update and rollback replace the data folder {} as a whole, which would \
                 move the managed database in {}. Nothing was changed. Use a data folder apart \
                 from it that does not contain the home of Psyche",
                self.data.display(),
                home.join("postgres").display()
            )
            .into());
        }
        Ok(())
    }

    fn plan(&self) -> Result<Plan> {
        let product: Vec<_> = self
            .tables
            .iter()
            .map(|(name, role)| (name.as_str(), *role))
            .collect();
        let plan = Plan::new(&product)?;
        match self.session_dir() {
            Ok(dir) => Ok(plan.with_sessions(std::sync::Arc::new(
                psys::recovery_sessions::RecoverySessions::new(dir),
            ))),
            Err(_) if !product.is_empty() => Ok(plan),
            Err(e) => Err(e),
        }
    }

    fn forge(&self, log: &Ledger) -> Result<Forge> {
        let root = psys::git::backed_up(&self.data).map_err(|e| e.1)?;
        Ok(Forge::new(root, log.clone()))
    }

    pub fn backups(&self, log: Ledger) -> Result<Backups> {
        let forge = self.forge(&log)?;
        Ok(Backups::open(
            &self.backups,
            self.plan()?.with_forge(&forge),
            log,
            self.interval_seconds,
            self.keep,
        )?)
    }

    /// One maintenance command at a time, in any process.
    pub fn lock(&self) -> Result<Held> {
        Held::new(&self.state, "maintenance already running")
    }

    async fn run(&self, args: &[&str]) -> Result<String> {
        let checkpoint = self.state.join("checkpoint");
        if args == ["backup", "init"] {
            let live = source().await?;
            let mut source = client(&live).await?;
            Forge::prepare(&source).await?;
            let log = if checkpoint.try_exists()? {
                self.ledger()?
            } else {
                if source
                    .query_opt("SELECT FROM psyche_seat.recovery LIMIT 1", &[])
                    .await
                    .map_err(Error::Database)?
                    .is_some()
                {
                    return Err(Error::Ledger.into());
                }
                Ledger::create_tracked(&self.ledger, &checkpoint)?
            };
            let plan = self.plan()?.with_forge(&self.forge(&log)?);
            plan.check_registration(&mut source).await?;
            // From here on a withdrawal also removes the copies in the
            // product's other tables, in the same transaction.
            plan.protect_copies(&mut source).await?;
            log.enroll(&mut source).await?;
            return Ok("enrolled; use backup due to run the schedule".into());
        }
        let mut sets = self.backups(self.ledger()?)?;
        let files = Arc::new(psys::files::store(&self.data).map_err(|e| e.1)?);
        match args {
            ["backup", "list"] => Ok(sets.list()?.join("\n")),
            ["backup", mode @ ("due" | "run")] => {
                let live = source().await?;
                let mut source = client(&live).await?;
                let overdue = *mode == "due" && sets.overdue()?;
                let set = sets.run(&mut source, &files, *mode == "run").await?;
                if set.is_some()
                    && let Err(error) = collect(&sets, &live, &mut source, files).await
                {
                    // The set is good. The next one tries this again.
                    writeln!(
                        io::stderr(),
                        "psyche: unused large files stay for now: {error}"
                    )?;
                }
                if overdue {
                    writeln!(io::stderr(), "psyche: a backup was overdue; caught up now")?;
                }
                Ok(set.unwrap_or_else(|| "not due".into()))
            }
            ["verify", id] => {
                sets.verify(id).await?;
                Ok(format!("verified {id}"))
            }
            ["restore", "inspect"] | ["restore", "confirm", _] => {
                let (_lease, mut target) = target(false).await?;
                let live = match has_live()? {
                    true => Some(source().await?),
                    false => None,
                };
                let mut db = match &live {
                    Some(live) => Some(client(live).await?),
                    None => None,
                };
                let result = self
                    .plan()?
                    .review(
                        &mut target,
                        db.as_mut(),
                        &self.ledger()?,
                        args.get(2).copied(),
                    )
                    .await?;
                Ok(result)
            }
            ["restore", id, dest] => {
                let dest = Path::new(dest);
                sets.verify(id).await?;
                // The folder is complete before an external store has its files.
                // Until then the same command goes on with them.
                let external = files.streamed().is_none();
                let pending = self.state.join("large-files-pending");
                let this = format!("{id}\n{}", std::path::absolute(dest)?.display());
                let going_on = external
                    && dest.try_exists()?
                    && !dest.join(".psyche-restore-pending").try_exists()?
                    && fs::read_to_string(&pending).is_ok_and(|text| text == this);
                if going_on {
                    return send(dest, &files, &pending).await;
                }
                if dest.try_exists()? && !dest.join(".psyche-restore-pending").try_exists()? {
                    return Err("restore requires a new folder".into());
                }
                if has_live()? {
                    let live = source().await?;
                    offline(&client(&live).await?).await?;
                }
                let (_lease, mut target) = target(!dest.try_exists()?).await?;
                if external {
                    let mut note = File::create(&pending)?;
                    note.write_all(this.as_bytes())?;
                    note.sync_all()?;
                }
                sets.restore(&mut target, id, dest).await?;
                if external {
                    return send(dest, &files, &pending).await;
                }
                Ok(RESTORED.into())
            }
            _ => Err("invalid maintenance command; see psyche --help".into()),
        }
    }
}

const RESTORED: &str =
    "restored. Run psyche restore inspect to see which permissions and dates changed";

/// A set brings its files back to the folder. Send the external store those it
/// has lost since.
async fn send(dest: &Path, files: &LargeFiles, pending: &Path) -> Result<String> {
    let restored = LargeFiles::built_in(dest.to_owned());
    restored.copy_missing(files).await.map_err(|error| {
        format!("restored, but the external store lacks files; run the same command again: {error}")
    })?;
    fs::remove_file(pending)?;
    Ok(RESTORED.into())
}

/// Remove large files that nothing has named for a week.
async fn collect(
    sets: &Backups,
    live: &Database,
    source: &mut Client,
    files: Arc<LargeFiles>,
) -> Result<()> {
    let sql = "SELECT to_regclass('psyche_files.objects') IS NOT NULL";
    if source.query_one(sql, &[]).await?.get::<_, bool>(0) {
        let config = Database::config(live.address()).map_err(|e| e.1)?;
        let catalog = Catalog::open(config, files).await?;
        sets.collect(source, &catalog).await?;
    }
    Ok(())
}

/// Whether there is a database beside the target of a restore. On a replacement
/// machine there is none, and nothing starts one for the question.
fn has_live() -> Result<bool> {
    if env::var_os(database::SETTING).is_some() {
        return Ok(true);
    }
    let unset = database::chosen().map_err(|e| e.1)?.is_some();
    let other = env::var_os(TARGET).is_none_or(|target| target != database::MANAGED);
    Ok(unset && other && database::server().map_err(|e| e.1)?.exists())
}

async fn source() -> Result<Database> {
    let setting = service::setting().map_err(|e| e.1)?;
    Ok(Database::open(&setting).await.map_err(|e| e.1)?)
}

async fn client(database: &Database) -> Result<Client> {
    connect(Database::config(database.address()).map_err(|e| e.1)?).await
}

pub async fn connect(config: Config) -> Result<Client> {
    let (client, driver) = config
        .connect(NoTls)
        .await
        .map_err(|error| match is_full(&error) {
            true => FULL,
            false => "cannot connect to local PostgreSQL",
        })?;
    tokio::spawn(driver);
    Ok(client)
}

pub async fn offline(db: &Client) -> Result<()> {
    // A client that has just left, such as our own last connection, needs a
    // moment to disappear.
    for _ in 0..40 {
        let busy: bool = db
            .query_one(
                "SELECT EXISTS (SELECT FROM pg_stat_activity WHERE datname=current_database()
             AND pid<>pg_backend_pid() AND (backend_type IS NULL OR backend_type='client backend'))",
                &[],
            )
            .await
            .map_err(|_| "cannot check database activity")?
            .get(0);
        if !busy {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Err("database in use; stop other clients first".into())
}

async fn target(prepare: bool) -> Result<(Database, Client)> {
    let setting = env::var(TARGET)
        .map_err(|_| format!("{TARGET} must specify a local PostgreSQL database"))?;
    let database = Database::open(&setting).await.map_err(|e| e.1)?;
    let mut config = Database::config(database.address()).map_err(|e| e.1)?;
    config.connect_timeout(Duration::from_secs(8));
    let mut db = connect(config.clone()).await?;
    offline(&db).await?;
    if prepare {
        PostgresSeat::prepare(config)
            .await
            .map_err(|_| "expected an empty target database with matching product tables")?;
        Forge::prepare(&db).await?;
        product::migrate(&mut db).await.map_err(|e| e.1)?;
    }
    Ok((database, db))
}

/// An update removes the folder it replaces, which can be the working folder.
/// Relative paths would then lead nowhere, here and in every command that this
/// one runs. Start over from a folder that stays, with absolute paths.
fn leave_folder(args: &[&str]) -> std::result::Result<(), Failure> {
    let stays = Path::new("/");
    if env::current_dir()? == stays {
        return Ok(());
    }
    // Without "..", because PostgreSQL limits the length of its folder's path.
    // An absolute path stays as it is: it can be a link made to be short.
    let resolve = |path: &Path| match path.canonicalize() {
        Ok(found) if path.is_relative() => Ok(found),
        _ => std::path::absolute(path),
    };
    let mut command = Command::new(env::current_exe()?);
    command.current_dir(stays);
    for (position, arg) in args.iter().enumerate() {
        match (args[0], position) {
            ("update", 1) => command.arg(resolve(Path::new(arg))?),
            _ => command.arg(arg),
        };
    }
    for name in ["PSYCHE_HOME", "PSYCHE_RECOVERY", "PSYCHE_PRODUCT", PROGRAMS] {
        if let Some(path) = env::var_os(name).filter(|path| !path.is_empty()) {
            command.env(name, resolve(Path::new(&path))?);
        }
    }
    // Returns only when it fails.
    Err(command.exec().into())
}

pub fn execute(args: &[String]) -> std::result::Result<Exit, Failure> {
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let watch = args == ["backup", "watch"];
    let scheduled = watch || args == ["backup", "due"];
    let Some(path) = env::var_os("PSYCHE_RECOVERY") else {
        let message = "backups disabled; configure PSYCHE_RECOVERY";
        if scheduled {
            writeln!(io::stdout(), "{message}")?;
            return Ok(Exit::Success);
        }
        return Err(Failure::new(Exit::Config, message));
    };
    if matches!(args[..], ["update", ..] | ["rollback"]) {
        leave_folder(&args)?;
    }
    let settings =
        Settings::load(Path::new(&path)).map_err(|e| Failure::new(Exit::Config, e.to_string()))?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    if matches!(args[0], "update" | "rollback") {
        let message = runtime
            .block_on(release(&settings, path.into(), &args))
            .map_err(|error| Failure::new(Exit::Failed, error.to_string()))?;
        writeln!(io::stdout(), "{message}")?;
        return Ok(Exit::Success);
    }
    let warn = |noted: io::Result<()>| match noted {
        Ok(()) => Ok(()),
        Err(error) => writeln!(
            io::stderr(),
            "psyche: a program without PSYCHE_RECOVERY will not find the ledger of what went out: {error}"
        ),
    };
    if matches!(args[0], "backup" | "restore") {
        warn(psys::recovery_sessions::remember(Path::new(&path)))?;
    }
    if !watch {
        let end = tick(&runtime, &settings, &args)?;
        if let ["restore", id, dest] = args[..]
            && !matches!(id, "inspect" | "confirm")
        {
            // The restore itself is complete.
            let dest = Path::new(dest);
            warn(psys::recovery_sessions::remember_in(dest, Path::new(&path)))?;
        }
        return Ok(end);
    }
    loop {
        if let Err(Failure(_, message)) = tick(&runtime, &settings, &["backup", "due"]) {
            writeln!(io::stderr(), "psyche: {message}")?;
        }
        std::thread::sleep(Duration::from_secs(settings.interval_seconds.get().min(60)));
    }
}

async fn release(settings: &Settings, recovery: PathBuf, args: &[&str]) -> Result<String> {
    let release = Release {
        settings,
        recovery,
        setting: service::setting().map_err(|e| e.1)?,
        installed: crate::bundle::unit(&env::current_exe()?),
    };
    match args {
        ["update", candidate, checksum] => release.update(Path::new(candidate), checksum).await,
        ["rollback"] => release.rollback().await,
        _ => Err("invalid maintenance command; see psyche --help".into()),
    }
}

fn tick(
    runtime: &tokio::runtime::Runtime,
    settings: &Settings,
    args: &[&str],
) -> std::result::Result<Exit, Failure> {
    let _lock = settings
        .lock()
        .map_err(|error| Failure::new(Exit::Failed, error.to_string()))?;
    match runtime.block_on(settings.run(args)) {
        Ok(message) => {
            if !message.is_empty() {
                writeln!(io::stdout(), "{message}")?;
            }
            Ok(Exit::Success)
        }
        // Each time, or the missing backups would go unnoticed.
        Err(error) => Err(Failure::new(Exit::Failed, error.to_string())),
    }
}
