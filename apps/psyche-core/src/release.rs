// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Moves an installation to a new version and back, with its database.
//!
//! The installation folder's lock covers both commands. Everything needed to
//! continue after an interruption is in the host's state folder:
//!
//! - `next` holds the running version and what is known about it, from before
//!   the new executable is installed until the new version has migrated.
//! - `previous` is that same folder once the update is complete. A database
//!   with the earlier schema and no rows belongs to it.
//! - `previous/switch` exists while a rollback replaces the installation. It
//!   names the end of the withdrawal ledger that the restored data includes.
//!
//! The databases beside the live one are named after the ledger or the backup
//! set, so they can only be this installation's. A seat migration is one
//! transaction. The live database therefore always has one whole schema.
use crate::{
    maintenance::{Result, Settings, connect, offline},
    update::{self, at, copy, digest, reached, rename, sync},
};
use psyche_core::database::{Database, SETTING};
use psyche_storage::{
    large_files::LargeFiles,
    recovery::{Databases, Error, Ledger},
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Serialize, Deserialize)]
struct Record {
    set: String,
    from: String,
    to: String,
    schema: i32,
}

pub struct Release<'a> {
    pub settings: &'a Settings,
    /// The settings file and database choice, passed on to other versions.
    pub recovery: PathBuf,
    pub setting: String,
    pub installed: PathBuf,
}

/// An update that failed after the new version had changed the database.
#[derive(Debug)]
struct Changed(String);

impl std::fmt::Display for Changed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Changed {}

struct Session {
    source: Database,
    databases: Databases,
    live: String,
    log: Ledger,
}

impl Session {
    fn own(&self, kind: &str) -> String {
        format!("psyche_{kind}_{}", self.log.id().simple())
    }
}

fn discard(folder: &Path) -> Result<()> {
    match fs::remove_dir_all(folder) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(at(folder)(error).into()),
        _ => Ok(()),
    }
}

fn write(path: &Path, bytes: &[u8]) -> Result<()> {
    let draft = path.with_extension("draft");
    let mut file = File::create(&draft).map_err(at(&draft))?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(at(&draft))?;
    reached();
    rename(&draft, path)?;
    sync(path.parent().ok_or("missing folder")?)?;
    Ok(())
}

fn record(folder: &Path) -> Result<Option<Record>> {
    match fs::read(folder.join("record.json")) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(at(folder)(error).into()),
    }
}

impl Release<'_> {
    fn next(&self) -> PathBuf {
        self.settings.state.join("next")
    }

    fn previous(&self) -> PathBuf {
        self.settings.state.join("previous")
    }

    /// A folder next to the live data, so that renaming cannot copy.
    fn data(&self, kind: &str, record: &Record) -> Result<PathBuf> {
        let mut name = self
            .settings
            .data
            .file_name()
            .ok_or("data must name a folder")?
            .to_owned();
        name.push(format!(".{kind}-{}", stamp(record)?));
        Ok(self.settings.data.with_file_name(name))
    }

    fn lock(&self) -> Result<File> {
        let folder = self
            .installed
            .parent()
            .ok_or("missing installation folder")?;
        let lock = File::open(folder).map_err(at(folder))?;
        lock.try_lock()
            .map_err(|_| "another update or rollback is running")?;
        update::recover(&self.installed)?;
        Ok(lock)
    }

    async fn open(&self) -> Result<Session> {
        let source = Database::open(&self.setting).await.map_err(|e| e.1)?;
        let client = connect(Database::config(source.address()).map_err(|e| e.1)?).await?;
        let live = client
            .query_one("SELECT current_database()", &[])
            .await
            .map_err(Error::Database)?
            .get(0);
        let admin = connect(Database::config(&source.beside("postgres")).map_err(|e| e.1)?).await?;
        Ok(Session {
            source,
            databases: Databases::new(admin),
            live,
            log: self.settings.ledger()?,
        })
    }

    async fn client(&self, session: &Session, name: &str) -> Result<tokio_postgres::Client> {
        connect(Database::config(&session.source.beside(name)).map_err(|e| e.1)?).await
    }

    fn other(&self, program: &Path, args: &[&str]) -> Command {
        let mut command = Command::new(program);
        command
            .args(args)
            .env("PSYCHE_RECOVERY", &self.recovery)
            .env(SETTING, &self.setting);
        command
    }

    pub async fn update(&self, candidate: &Path, checksum: &str) -> Result<String> {
        let _lock = self.lock()?;
        let mut session = self.open().await?;
        let result = {
            let _state = self.settings.lock()?;
            self.advance(&mut session, candidate, checksum).await
        };
        match result {
            Err(error) if error.is::<Changed>() => {
                self.back(&mut session).await?;
                Err(
                    format!("update failed, the earlier version and its data are back: {error}")
                        .into(),
                )
            }
            result => result,
        }
    }

    async fn advance(
        &self,
        session: &mut Session,
        candidate: &Path,
        checksum: &str,
    ) -> Result<String> {
        if self.previous().join("switch").exists() {
            return Err("a rollback is unfinished; run psyche rollback first".into());
        }
        let checksum = checksum.to_ascii_lowercase();
        let finished = self.settle(session).await?;
        let from = digest(&self.installed)?;
        if from == checksum {
            return Ok(match finished {
                Some(set) => format!("updated; recovery set {set}"),
                None => "this version is already installed".into(),
            });
        }
        let source = self.client(session, &session.live).await?;
        offline(&source).await?;
        drop(source);
        let rehearsal = session.own("rehearsal");
        session
            .databases
            .copy(&session.live, &rehearsal)
            .await
            .map_err(in_use)?;
        reached();
        let result = self
            .replace(session, &rehearsal, candidate, &from, &checksum)
            .await;
        let set = match result {
            Ok(set) => set,
            Err(error) => {
                // Otherwise the new executable stayed, and a rerun goes on.
                if digest(&self.installed)? == from {
                    self.drop_next(session).await?;
                }
                return Err(error);
            }
        };
        self.settle(session).await?;
        Ok(format!("updated; recovery set {set}"))
    }

    /// Back up, rehearse the restore and install, all under the source locks.
    async fn replace(
        &self,
        session: &Session,
        rehearsal: &str,
        candidate: &Path,
        from: &str,
        to: &str,
    ) -> Result<String> {
        let mut sets = self.settings.backups(session.log.clone())?;
        let files = LargeFiles::built_in(self.settings.data.clone());
        let mut trial = self.client(session, rehearsal).await?;
        sets.clear(&mut trial).await?;
        reached();
        let mut source = self.client(session, &session.live).await?;
        offline(&source).await?;
        let schema = schema(&source).await?;
        let set = sets
            .upgrade(&mut source, &mut trial, &files, |set| {
                self.stage(&Record {
                    set: set.into(),
                    from: from.into(),
                    to: to.into(),
                    schema,
                })
                .and_then(|()| Ok(update::install(&self.installed, candidate, to)?))
                .map_err(|cause| Error::Io(io::Error::other(cause.to_string())))
            })
            .await?;
        Ok(set)
    }

    fn stage(&self, record: &Record) -> Result<()> {
        let next = self.next();
        discard(&next)?;
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&next)
            .map_err(at(&next))?;
        reached();
        copy(&self.installed, &next.join("psyche"), &record.from, 0o700)?;
        write(&next.join("record.json"), &serde_json::to_vec(record)?)?;
        sync(&self.settings.state)?;
        Ok(())
    }

    async fn drop_next(&self, session: &Session) -> Result<()> {
        session.databases.remove(&session.own("rehearsal")).await?;
        discard(&self.next())
    }

    /// Finish an update whose executable is installed and drop one that never
    /// got that far. Returns the set of a finished update.
    async fn settle(&self, session: &mut Session) -> Result<Option<String>> {
        let next = self.next();
        let Some(record) = record(&next)? else {
            discard(&next)?;
            return Ok(None);
        };
        let current = digest(&self.installed)?;
        if current == record.from {
            self.drop_next(session).await?;
            return Ok(None);
        }
        if current != record.to {
            return Err("the installed executable is neither side of the unfinished update".into());
        }
        let output = self
            .other(&self.installed, &["migrate"])
            .output()
            .map_err(at(&self.installed))?;
        reached();
        if output.status.success() {
            self.promote(session).await?;
            return Ok(Some(record.set));
        }
        let cause = last_line(&output.stderr);
        let source = self.client(session, &session.live).await?;
        if schema(&source).await? == record.schema {
            update::install(&self.installed, &next.join("psyche"), &record.from)?;
            self.drop_next(session).await?;
            return Err(format!("update failed, the earlier version is in place: {cause}").into());
        }
        drop(source);
        self.promote(session).await?;
        Err(Changed(cause).into())
    }

    /// Keep the replaced version as the one to go back to.
    async fn promote(&self, session: &Session) -> Result<()> {
        let (rehearsal, previous) = (session.own("rehearsal"), session.own("previous"));
        if session.databases.exists(&rehearsal).await? {
            session.databases.remove(&previous).await?;
            reached();
            session.databases.rename(&rehearsal, &previous).await?;
            reached();
        }
        discard(&self.previous())?;
        reached();
        rename(&self.next(), &self.previous())?;
        sync(&self.settings.state)?;
        Ok(())
    }

    pub async fn rollback(&self) -> Result<String> {
        let _lock = self.lock()?;
        let mut session = self.open().await?;
        {
            let _state = self.settings.lock()?;
            match self.settle(&mut session).await {
                Err(error) if error.is::<Changed>() => {}
                result => drop(result?),
            }
        }
        self.back(&mut session).await
    }

    async fn back(&self, session: &mut Session) -> Result<String> {
        discard(&self.settings.state.join("retired"))?;
        let previous = self.previous();
        let record = record(&previous)?.ok_or("there is no update to take back")?;
        let undone = format!("psyche_undone_{}", stamp(&record)?);
        if !session.databases.exists(&undone).await? {
            let current = digest(&self.installed)?;
            if current != record.from && current != record.to {
                return Err("the installed executable is not the one from the last update".into());
            }
            if self.restored(session)?.is_none() {
                self.restore(session, &record).await?;
            }
            let _state = self.settings.lock()?;
            self.switch(session, &record, &undone).await?;
        }
        session.databases.remove(&session.own("previous")).await?;
        reached();
        let retired = self.settings.state.join("retired");
        rename(&previous, &retired)?;
        sync(&self.settings.state)?;
        discard(&retired)?;
        let mut kept = format!("database {undone}");
        let aside = self.data("undone", &record)?;
        if aside.exists() {
            kept.push_str(&format!(" and folder {}", aside.display()));
        }
        Ok(format!(
            "the earlier version and its data are back; the newer state is kept in {kept}. \
             Review permissions and schedules before enabling delivery"
        ))
    }

    /// The marker, if the restored copy still includes every withdrawal.
    fn restored(&self, session: &Session) -> Result<Option<String>> {
        let head = session.log.checkpoint()?.head.to_string();
        Ok(fs::read_to_string(self.previous().join("switch"))
            .ok()
            .filter(|mark| *mark == head))
    }

    /// Only the earlier version knows its own schema, so it restores the set.
    /// Nothing that is in use changes here.
    async fn restore(&self, session: &Session, record: &Record) -> Result<()> {
        let data = &self.settings.data;
        if let (Ok(live), Some(Ok(parent))) = (
            data.metadata(),
            data.parent().map(|parent| parent.metadata()),
        ) && live.dev() != parent.dev()
        {
            return Err("the data folder is a mount point and cannot be replaced".into());
        }
        let program = self.previous().join("psyche");
        if digest(&program)? != record.from {
            return Err(at(&program)("does not match the recorded checksum").into());
        }
        let source = self.client(session, &session.live).await?;
        offline(&source).await?;
        drop(source);
        let mark = self.previous().join("switch");
        if mark.exists() {
            fs::remove_file(&mark).map_err(at(&mark))?;
            sync(&self.previous())?;
        }
        let dest = self.data("restored", record)?;
        discard(&dest)?;
        let restored = session.own("restored");
        session
            .databases
            .copy(&session.own("previous"), &restored)
            .await?;
        reached();
        let folder = dest.to_str().ok_or("data must be a UTF-8 path")?;
        let output = self
            .other(&program, &["restore", &record.set, folder])
            .env("PSYCHE_TARGET_POSTGRES", session.source.beside(&restored))
            .output()
            .map_err(at(&program))?;
        reached();
        if !output.status.success() {
            return Err(format!(
                "cannot restore the earlier data, nothing was changed: {}",
                last_line(&output.stderr)
            )
            .into());
        }
        let head = session.log.checkpoint()?.head.to_string();
        write(&mark, head.as_bytes())
    }

    /// The database goes last. Until then the earlier executable refuses the
    /// newer schema, so nothing can use a mixture.
    async fn switch(&self, session: &mut Session, record: &Record, undone: &str) -> Result<()> {
        let source = self.client(session, &session.live).await?;
        offline(&source).await?;
        drop(source);
        if digest(&self.installed)? == record.to {
            update::install(
                &self.installed,
                &self.previous().join("psyche"),
                &record.from,
            )?;
            reached();
        }
        let data = &self.settings.data;
        let (dest, aside) = (self.data("restored", record)?, self.data("undone", record)?);
        if dest.exists() {
            if aside.exists() {
                // An earlier attempt put a restored copy here, which a later
                // withdrawal made stale. The real data is already aside.
                discard(data)?;
            } else if data.exists() {
                rename(data, &aside)?;
            }
            rename(&dest, data)?;
            sync(data.parent().ok_or("missing data folder")?)?;
        }
        let expected = self.restored(session)?;
        let log = session.log.clone();
        let restored = session.own("restored");
        session
            .databases
            .switch(&session.live, &restored, undone, || {
                match (expected, log.checkpoint()?.head.to_string()) {
                    (Some(mark), head) if mark == head => Ok(()),
                    _ => Err(Error::Mismatch(
                        "something was withdrawn meanwhile; run psyche rollback again".into(),
                    )),
                }
            })
            .await
            .map_err(in_use)?;
        reached();
        Ok(())
    }
}

fn in_use(error: Error) -> Box<dyn std::error::Error> {
    match error {
        Error::Busy => "database in use; stop other clients first".into(),
        error => error.into(),
    }
}

fn stamp(record: &Record) -> Result<&str> {
    record
        .set
        .strip_prefix("set-")
        .filter(|digits| digits.bytes().all(|b| b.is_ascii_digit()))
        .ok_or_else(|| "invalid update record".into())
}

fn last_line(output: &[u8]) -> String {
    let text = String::from_utf8_lossy(output);
    let line = text.lines().rfind(|line| !line.trim().is_empty());
    let line = line.unwrap_or("no message").trim();
    line.strip_prefix("psyche: ").unwrap_or(line).to_owned()
}

async fn schema(db: &tokio_postgres::Client) -> Result<i32> {
    Ok(db
        .query_one(
            "SELECT coalesce(max(version),0) FROM psyche_seat.migrations",
            &[],
        )
        .await
        .map_err(Error::Database)?
        .get(0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::tests::crash_at;
    use psyche_storage::server::Server;
    use std::{
        env,
        os::unix::fs::PermissionsExt,
        sync::atomic::{AtomicUsize, Ordering},
        thread,
    };

    struct Fixture {
        folder: tempfile::TempDir,
        settings: Settings,
        address: String,
    }

    fn program(path: &Path, version: &str) {
        // A short script stands in for the large executable that it starts.
        let real = env::var(version).unwrap();
        fs::write(path, format!("#!/bin/sh\nexec '{real}' \"$@\"\n")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    impl Fixture {
        fn new(server: &Server, name: &str) -> Self {
            let folder = tempfile::tempdir().unwrap();
            let root = folder.path();
            for path in ["bin", "state", "ledger", "sets", "live/data"] {
                fs::create_dir_all(root.join(path)).unwrap();
            }
            fs::write(root.join("live/data/version"), "live").unwrap();
            program(&root.join("bin/psyche"), "PSYCHE_EARLIER");
            program(&root.join("later"), "PSYCHE_LATER");
            let text = serde_json::json!({
                "backups":root.join("sets"),"ledger":root.join("ledger"),
                "state":root.join("state"),"data":root.join("live/data"),
                "interval_seconds":3600,"keep":2,
                "tables":[["lab.chat","conversation"],["lab.permissions","permission"],
                          ["lab.work","unfinished"],["lab.dates","schedule"]]
            });
            fs::write(root.join("recovery.json"), text.to_string()).unwrap();
            let f = Self {
                settings: Settings::load(&root.join("recovery.json")).unwrap(),
                address: server.connection(name),
                folder,
            };
            f.block_on(server.create(name)).unwrap();
            for args in [&["migrate"][..], &["backup", "init"]] {
                if args[0] == "backup" {
                    f.sql(
                        "CREATE SCHEMA lab;
                         CREATE TABLE lab.chat(seat bigint, source text, message text);
                         CREATE TABLE lab.permissions(allowed boolean);
                         CREATE TABLE lab.work(step int); CREATE TABLE lab.dates(due date);",
                    );
                }
                let release = f.release();
                let out = release.other(&release.installed, args).output().unwrap();
                assert!(out.status.success(), "{}", last_line(&out.stderr));
            }
            f.sql(
                "INSERT INTO psyche_seat.seats(name) VALUES ('lab');
                 INSERT INTO psyche_seat.sources VALUES (1,'regret',1,NULL),(1,'keep',1,NULL);
                 INSERT INTO lab.chat VALUES (1,'regret','forgotten'),(1,'keep','intact');",
            );
            f
        }

        fn block_on<T>(&self, work: impl Future<Output = T>) -> T {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(work)
        }

        async fn client(&self) -> tokio_postgres::Client {
            connect(Database::config(&self.address).unwrap())
                .await
                .unwrap()
        }

        fn sql(&self, text: &str) {
            self.block_on(async { self.client().await.batch_execute(text).await })
                .unwrap();
        }

        fn release(&self) -> Release<'_> {
            Release {
                settings: &self.settings,
                recovery: self.folder.path().join("recovery.json"),
                setting: self.address.clone(),
                installed: self.folder.path().join("bin/psyche"),
            }
        }

        fn update(&self) -> std::result::Result<String, String> {
            let later = self.folder.path().join("later");
            let sum = digest(&later).unwrap();
            self.block_on(self.release().update(&later, &sum))
                .map_err(|e| e.to_string())
        }

        fn rollback(&self) -> std::result::Result<String, String> {
            self.block_on(self.release().rollback())
                .map_err(|e| e.to_string())
        }

        /// The state that a person would find now.
        fn found(&self) -> (bool, bool) {
            let installed = fs::read_to_string(self.release().installed).unwrap();
            let migrated = self.block_on(async {
                let row = self
                    .client()
                    .await
                    .query_one(
                        "SELECT (SELECT max(version) FROM psyche_seat.migrations),
                                EXISTS (SELECT FROM information_schema.columns
                                        WHERE column_name='moved')",
                        &[],
                    )
                    .await
                    .unwrap();
                let schema: i32 = row.get(0);
                let changed: bool = row.get(1);
                assert_eq!(schema == 8, changed, "half-migrated");
                changed
            });
            (
                installed.contains(&env::var("PSYCHE_LATER").unwrap()),
                migrated,
            )
        }

        fn messages(&self) -> Vec<String> {
            self.block_on(async {
                self.client()
                    .await
                    .query("SELECT message FROM lab.chat ORDER BY 1", &[])
                    .await
                    .unwrap()
                    .iter()
                    .map(|row| row.get(0))
                    .collect()
            })
        }

        fn forget(&self) {
            let log = self.settings.ledger().unwrap();
            log.withdraw(&log.id().to_string(), "lab", "regret")
                .unwrap();
            self.block_on(async {
                self.client()
                    .await
                    .execute(
                        include_str!("../../../crates/seat-pg/src/withdraw.sql"),
                        &[&1_i64, &"regret"],
                    )
                    .await
            })
            .unwrap();
        }

        fn leftovers(&self) -> Vec<String> {
            fs::read_dir(&self.settings.state)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .filter(|name| name != "checkpoint" && name != "previous")
                .collect()
        }
    }

    /// Runs `check` for step 0, 1, ... until it reports that nothing was left
    /// to interrupt.
    fn every_step(check: impl Fn(&Server, usize) -> bool + Sync) {
        let folder = tempfile::tempdir().unwrap();
        let programs = PathBuf::from(env::var_os("PSYCHE_POSTGRES_PROGRAMS").unwrap());
        let server = Server::new(&programs, folder.path()).unwrap();
        let _lease = server.lease().unwrap();
        let next = AtomicUsize::new(0);
        let end = AtomicUsize::new(usize::MAX);
        thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    loop {
                        let step = next.fetch_add(1, Ordering::Relaxed);
                        if step >= end.load(Ordering::Relaxed) {
                            return;
                        }
                        if !check(&server, step) {
                            end.fetch_min(step, Ordering::Relaxed);
                        }
                    }
                });
            }
        });
        let steps = end.load(Ordering::Relaxed);
        assert!(steps > 20, "only {steps} steps were interrupted");
    }

    const EARLIER: (bool, bool) = (false, false);
    const LATER: (bool, bool) = (true, true);

    #[test]
    #[ignore = "run tests/update.sh, which builds the later version"]
    fn an_update_interrupted_at_any_step_is_finished_or_taken_back() {
        every_step(|server, step| {
            let f = Fixture::new(server, &format!("update_{step}"));
            let interrupted = crash_at(step, || f.update()).is_none();
            // The later program may meet the earlier schema, which it can
            // migrate. The reverse would lock a person out.
            assert_ne!(f.found(), (false, true), "step {step}");
            assert_eq!(f.messages(), ["forgotten", "intact"]);
            if step % 2 == 0 {
                f.update().unwrap_or_else(|e| panic!("step {step}: {e}"));
                assert_eq!(f.found(), LATER, "step {step}");
                assert_eq!(f.messages(), ["forgotten", "intact"]);
                f.rollback().unwrap_or_else(|e| panic!("step {step}: {e}"));
            } else if let Err(cause) = f.rollback() {
                assert_eq!(cause, "there is no update to take back", "step {step}");
            }
            assert_eq!(f.found(), EARLIER, "step {step}");
            assert_eq!(f.messages(), ["forgotten", "intact"]);
            assert!(f.leftovers().is_empty(), "{:?}", f.leftovers());
            interrupted
        });
    }

    #[test]
    #[ignore = "run tests/update.sh, which builds the later version"]
    fn a_rollback_interrupted_at_any_step_finishes_without_forgotten_words() {
        every_step(|server, step| {
            let f = Fixture::new(server, &format!("rollback_{step}"));
            f.update().unwrap();
            f.sql("UPDATE lab.chat SET message='changed later' WHERE source='keep'");
            let interrupted = crash_at(step, || f.rollback()).is_none();
            // The person forgets something before anyone continues.
            f.forget();
            match f.rollback() {
                Ok(_) => {}
                Err(cause) => {
                    assert_eq!(cause, "there is no update to take back", "step {step}");
                }
            }
            assert_eq!(f.found(), EARLIER, "step {step}");
            assert_eq!(f.messages(), ["intact"], "step {step}");
            assert!(!f.settings.data.join("version").exists());
            let aside = fs::read_dir(f.folder.path().join("live"))
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .find(|path| *path != f.settings.data)
                .unwrap();
            assert_eq!(fs::read_to_string(aside.join("version")).unwrap(), "live");
            f.rollback().unwrap_err();
            assert!(f.leftovers().is_empty(), "{:?}", f.leftovers());
            interrupted
        });
    }
}
