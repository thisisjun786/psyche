// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Trusted local operator commands. Do not load model or session settings.
use crate::update;
use psyche_core::{cli::Exit, program::Failure};
use psyche_seat_pg::{PostgresSeat, local_config};
use psyche_storage::{
    large_files::LargeFiles,
    recovery::{Backups, Error, Ledger, Plan, Role, forge::Forge},
};
use serde::Deserialize;
use std::{
    env,
    fs::{self, File},
    io::{self, Write},
    num::{NonZeroU64, NonZeroUsize},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio_postgres::{Client, Config, NoTls};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const SOURCE: &str = "PSYCHE_SEAT_POSTGRES";
const TARGET: &str = "PSYCHE_TARGET_POSTGRES";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    backups: PathBuf,
    state: PathBuf,
    ledger: PathBuf,
    data: PathBuf,
    interval_seconds: NonZeroU64,
    keep: NonZeroUsize,
    tables: Vec<(String, Role)>,
}

impl Settings {
    fn load(path: &Path) -> Result<Self> {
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
        Ok(settings)
    }

    async fn run(&self, args: &[&str]) -> Result<String> {
        let product: Vec<_> = self
            .tables
            .iter()
            .map(|(name, role)| (name.as_str(), *role))
            .collect();
        let plan = Plan::new(&product)?;
        let checkpoint = self.state.join("checkpoint");
        if args == ["backup", "init"] {
            let mut source = connect(database(SOURCE)?).await?;
            Forge::prepare(&source).await?;
            let log = if checkpoint.try_exists()? {
                Ledger::open_tracked(&self.ledger, &checkpoint)?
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
            plan.with_forge(&Forge::new(self.data.join("git"), log.clone()))
                .check_registration(&mut source)
                .await?;
            log.enroll(&mut source).await?;
            return Ok("enrolled; use backup due to run the schedule".into());
        }
        let log = Ledger::open_tracked(&self.ledger, &checkpoint)?;
        let forge = Forge::new(self.data.join("git"), log.clone());
        let mut sets = Backups::open(
            &self.backups,
            plan.with_forge(&forge),
            log,
            self.interval_seconds,
            self.keep,
        )?;
        let files = LargeFiles::built_in(self.data.clone());
        match args {
            ["backup", "list"] => Ok(sets.list()?.join("\n")),
            ["backup", mode @ ("due" | "run")] => {
                let mut source = connect(database(SOURCE)?).await?;
                let overdue = *mode == "due" && sets.overdue()?;
                let set = sets.run(&mut source, &files, *mode == "run").await?;
                if overdue {
                    writeln!(io::stderr(), "psyche: a backup was overdue; caught up now")?;
                }
                Ok(set.unwrap_or_else(|| "not due".into()))
            }
            ["verify", id] => {
                sets.verify(id).await?;
                Ok(format!("verified {id}"))
            }
            ["restore", id, dest] => {
                let dest = Path::new(dest);
                sets.verify(id).await?;
                if dest.try_exists()? {
                    return Err("restore requires a new folder".into());
                }
                let mut target = target().await?;
                sets.restore(&mut target, id, dest).await?;
                Ok("restored; review permissions and schedules before enabling delivery".into())
            }
            ["update", candidate, checksum] => {
                let installed = env::current_exe()?;
                let lock = File::open(installed.parent().ok_or("missing installation folder")?)?;
                lock.try_lock().map_err(|_| "another update is running")?;
                update::recover(&installed)?;
                let mut source = connect(database(SOURCE)?).await?;
                offline(&source).await?;
                let mut trial = target().await?;
                let id = sets
                    .upgrade(&mut source, &mut trial, &files, || {
                        update::install(&installed, Path::new(candidate), checksum)
                            .map_err(|cause| Error::Io(io::Error::other(cause)))
                    })
                    .await?;
                Ok(format!("updated; recovery set {id}"))
            }
            _ => Err("invalid maintenance command; see psyche --help".into()),
        }
    }
}

fn database(key: &str) -> Result<Config> {
    let (mut config, _) = env::var(key)
        .ok()
        .and_then(|s| local_config(&s).ok())
        .ok_or_else(|| format!("{key} must specify a local PostgreSQL database"))?;
    config.connect_timeout(Duration::from_secs(8));
    Ok(config)
}

async fn connect(config: Config) -> Result<Client> {
    let (client, driver) = config
        .connect(NoTls)
        .await
        .map_err(|_| "cannot connect to local PostgreSQL")?;
    tokio::spawn(driver);
    Ok(client)
}

async fn offline(db: &Client) -> Result<()> {
    let busy: bool = db
        .query_one(
            "SELECT EXISTS (SELECT FROM pg_stat_activity WHERE datname=current_database()
         AND pid<>pg_backend_pid() AND (backend_type IS NULL OR backend_type='client backend'))",
            &[],
        )
        .await
        .map_err(|_| "cannot check database activity")?
        .get(0);
    if busy {
        return Err("database in use; stop other clients first".into());
    }
    Ok(())
}

async fn target() -> Result<Client> {
    let config = database(TARGET)?;
    let db = connect(config.clone()).await?;
    offline(&db).await?;
    PostgresSeat::prepare(config)
        .await
        .map_err(|_| "expected an empty target database with matching product tables")?;
    Forge::prepare(&db).await?;
    Ok(db)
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
    let settings =
        Settings::load(Path::new(&path)).map_err(|e| Failure::new(Exit::Config, e.to_string()))?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    if !watch {
        return tick(&runtime, &settings, &args);
    }
    loop {
        if let Err(Failure(_, message)) = tick(&runtime, &settings, &["backup", "due"]) {
            writeln!(io::stderr(), "psyche: {message}")?;
        }
        std::thread::sleep(Duration::from_secs(settings.interval_seconds.get().min(60)));
    }
}

fn tick(
    runtime: &tokio::runtime::Runtime,
    settings: &Settings,
    args: &[&str],
) -> std::result::Result<Exit, Failure> {
    let scheduled = args == ["backup", "due"];
    let lock = File::open(&settings.state)?;
    lock.try_lock()
        .map_err(|_| Failure::new(Exit::Failed, "maintenance already running"))?;
    let warning = settings.state.join("backup-failed");
    match runtime.block_on(settings.run(args)) {
        Ok(message) => {
            if (scheduled || args == ["backup", "run"]) && warning.try_exists()? {
                fs::remove_file(warning)?;
            }
            if !message.is_empty() {
                writeln!(io::stdout(), "{message}")?;
            }
            Ok(Exit::Success)
        }
        Err(error) => {
            // A recurring timer still sees failure on every unsuccessful tick.
            if scheduled
                && let Err(e) = File::create_new(warning)
                && e.kind() == io::ErrorKind::AlreadyExists
            {
                return Ok(Exit::Failed);
            }
            Err(Failure::new(Exit::Failed, error.to_string()))
        }
    }
}
