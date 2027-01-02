// SPDX-License-Identifier: AGPL-3.0-only
//! Moves an installation to a new version and back, with its database.
//!
//! The installation folder's lock covers both commands. Everything needed to
//! continue after an interruption is in the host's state folder:
//!
//! - `next` holds the running version and what is known about it, from before
//!   the new executable is installed until the new version has migrated.
//! - `previous` is that same folder once the update is complete. A database
//!   with the earlier schema and no rows belongs to it. A file `broken` in
//!   either folder says that the new version failed after it had changed the
//!   database, and has to be taken back.
//! - `previous/switch` exists while a rollback replaces the installation. It
//!   names the last ledger event before the restore began. A later one, such as
//!   a withdrawal, makes the restored data unusable. While a new restore runs
//!   it is empty. It never disappears before the rollback is complete, because
//!   without it nobody could tell why the live database is closed.
//! - `restart` exists from before an archive is replaced until the managed
//!   server runs the programs of the installed one. It says `start` once the
//!   server that a person keeps running has been stopped for that.
//!
//! The databases beside the live one are named after the ledger, so they can
//! only be this installation's. Two installations on one server can share the
//! time in a set's name. A seat migration is one
//! transaction. The live database therefore always has one whole schema.
use crate::{
    bundle::program,
    maintenance::{Held, Result, Settings, connect, offline},
    update::{self, at, copy, digest, reached, rename, sync},
};
use psys::database::{Database, FILE, MANAGED, PROGRAMS, SETTING, STORAGE, programs, server_of};
use psys_storage::recovery::{Databases, Error, Ledger};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Path, PathBuf},
    process::Command,
};
use tokio_postgres::error::SqlState;

const FOREIGN: &str = "PSYCHE_SEAT_POSTGRES does not name the database of this installation";
const MISSED: &str = "the installation changed meanwhile; run psyche rollback again";

#[derive(Serialize, Deserialize)]
struct Record {
    /// What to replace: the folder of an unpacked archive or an executable.
    /// The copy in the state folder can roll back too, because the new version
    /// may not start.
    installed: PathBuf,
    database: String,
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

    /// Where a rollback of this update keeps the replaced database.
    fn undone(&self, record: &Record) -> Result<String> {
        // Hexadecimal, because PostgreSQL cuts names after 63 bytes.
        let time: u64 = stamp(record)?.parse()?;
        Ok(format!("{}_{time:016x}", self.own("undone")))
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

fn text(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(at(path)(error).into()),
    }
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

    fn lock(&self) -> Result<Held> {
        let folder = self
            .installed
            .parent()
            .ok_or("missing installation folder")?;
        let lock = Held::new(folder, "another update or rollback is running")?;
        update::recover(&self.installed)?;
        Ok(lock)
    }

    async fn open(&self) -> Result<Session> {
        self.settings.check_release_layout(&self.setting)?;
        let source = Database::open_for(&self.setting, &program(&self.installed))
            .await
            .map_err(|e| e.1)?;
        let config = Database::config(source.address()).map_err(|e| e.1)?;
        let live = config
            .get_dbname()
            .or(config.get_user())
            .ok_or("name the database in PSYCHE_SEAT_POSTGRES")?
            .to_owned();
        // This connection stays open, so it must not be in the live database.
        let neutral = match live.as_str() {
            "postgres" => "template1",
            _ => "postgres",
        };
        let admin = connect(Database::config(&source.beside(neutral)).map_err(|e| e.1)?).await?;
        let session = Session {
            source,
            databases: Databases::new(admin),
            live,
            log: self.settings.ledger()?,
        };
        // Everything below renames and removes databases. A closed one can only
        // be continued by the rollback that closed it.
        if session.databases.is_open(&session.live).await? {
            let bound = self
                .client(&session, &session.live)
                .await?
                .query_opt("SELECT ledger::text FROM psyche_seat.recovery", &[])
                .await
                .or_else(|error| match error.code() {
                    Some(
                        &SqlState::UNDEFINED_TABLE
                        | &SqlState::UNDEFINED_COLUMN
                        | &SqlState::INVALID_SCHEMA_NAME,
                    ) => Ok(None),
                    _ => Err(in_use(Error::Database(error))),
                })?;
            if !bound.is_some_and(|row| row.get::<_, &str>(0) == session.log.id().to_string()) {
                return Err(FOREIGN.into());
            }
        } else if !self.previous().join("switch").exists() {
            return Err(FOREIGN.into());
        }
        Ok(session)
    }

    /// The database an update was made in is the only one it may go back in.
    fn own_record(&self, session: &Session, folder: &Path) -> Result<Option<Record>> {
        let record = record(folder)?;
        if record.as_ref().is_some_and(|r| r.database != session.live) {
            return Err(FOREIGN.into());
        }
        Ok(record)
    }

    /// Settle which executable is the installed one, before anything changes.
    /// A program outside the state folder is, if the record names it or if it
    /// is the one the update installed, wherever that has been moved since.
    fn locate(&mut self, rolling_back: bool) -> Result<()> {
        let place = |path: &Path| path.canonicalize();
        let rescue = place(&self.installed)
            .is_ok_and(|p| place(&self.settings.state).is_ok_and(|state| p.starts_with(state)));
        for (folder, unfinished) in [(self.next(), true), (self.previous(), false)] {
            let Some(record) = record(&folder)? else {
                continue;
            };
            let recorded = place(&record.installed).ok();
            if recorded.is_some() && recorded == place(&self.installed).ok() {
                continue;
            }
            let name = record.installed.display();
            if rescue {
                if !rolling_back {
                    return Err(format!("the installed program is {name}; use that one").into());
                }
                if recorded.is_none() {
                    return Err(format!(
                        "the installed program {name} is missing. Put it back, or run rollback \
                         from where it is now"
                    )
                    .into());
                }
                self.installed = record.installed;
                continue;
            }
            // An update replaces a complete record, so a stale one is no reason
            // to refuse it.
            let stale = !rolling_back && !unfinished && recorded.is_none();
            if !stale && digest(&self.installed)? != record.to {
                return Err(format!(
                    "the installed program is {name}; use that one. If it does not start, use {}",
                    program(&folder.join("psyche")).display()
                )
                .into());
            }
        }
        if rescue && !rolling_back {
            return Err("this is a saved copy; use the installed program".into());
        }
        Ok(())
    }

    /// Record the place that `locate` found. After an interruption only the
    /// record can tell the installed program from another copy of it.
    fn adopt(&self) -> Result<()> {
        let _state = self.settings.lock()?;
        for folder in [self.next(), self.previous()] {
            if let Some(mut record) = record(&folder)?
                && record.installed != self.installed
            {
                record.installed.clone_from(&self.installed);
                write(&folder.join("record.json"), &serde_json::to_vec(&record)?)?;
            }
        }
        Ok(())
    }

    async fn client(&self, session: &Session, name: &str) -> Result<tokio_postgres::Client> {
        connect(Database::config(&session.source.beside(name)).map_err(|e| e.1)?).await
    }

    /// The product folder that belongs to `unit`, if the selected one is part of
    /// the installed archive. Its contract fits only the version it came with.
    fn product(&self, unit: &Path) -> Option<PathBuf> {
        let selected = std::env::var_os("PSYCHE_PRODUCT")?;
        let selected = Path::new(&selected);
        let selected = selected
            .canonicalize()
            .or_else(|_| std::path::absolute(selected))
            .ok()?;
        let inside = selected.strip_prefix(&self.installed).ok()?;
        Some(unit.join(inside))
    }

    /// The unit can be a copy that has no database programs next to it.
    fn other(&self, unit: &Path, args: &[&str]) -> Result<Command> {
        let mut command = Command::new(program(unit));
        command
            .args(args)
            .env("PSYCHE_RECOVERY", &self.recovery)
            .env(SETTING, &self.setting)
            .env(
                PROGRAMS,
                programs(&program(&self.installed)).map_err(|e| e.1)?,
            );
        if let Some(product) = self.product(unit) {
            if product.exists() {
                command.env("PSYCHE_PRODUCT", product);
            } else {
                command.env_remove("PSYCHE_PRODUCT");
            }
        }
        Ok(command)
    }

    pub async fn update(mut self, candidate: &Path, checksum: &str) -> Result<String> {
        self.locate(false)?;
        let _lock = self.lock()?;
        self.adopt()?;
        let mut session = self.open().await?;
        let result = {
            let _state = self.settings.lock()?;
            self.advance(&mut session, candidate, checksum).await
        };
        match result {
            Err(error) if error.is::<Changed>() => {
                let kept = self.back(&mut session).await?;
                self.restart(session)?;
                Err(format!(
                    "update failed, the earlier version and its data are back: {error}. {kept}"
                )
                .into())
            }
            Ok(reply) => {
                self.restart(session)?;
                Ok(reply)
            }
            result => result,
        }
    }

    fn restart_mark(&self) -> PathBuf {
        self.settings.state.join("restart")
    }

    /// Called before an archive is replaced, so that no interruption can hide
    /// that the server still runs the replaced programs.
    fn plan_restart(&self) -> Result<()> {
        let mark = self.restart_mark();
        if self.setting != MANAGED || !self.installed.is_dir() || mark.exists() {
            return Ok(());
        }
        write(&mark, b"")
    }

    /// The managed server can still run the replaced archive's programs. One
    /// that a person keeps running would do so until the next stop.
    fn restart(&self, session: Session) -> Result<()> {
        drop(session);
        let mark = self.restart_mark();
        let Some(stopped) = text(&mark)? else {
            return Ok(());
        };
        if self.setting != MANAGED {
            return Ok(());
        }
        let server = server_of(&program(&self.installed)).map_err(|e| e.1)?;
        let restarted = (|| -> Result<()> {
            if server.ready()? {
                write(&mark, b"start")?;
                server.stop()?;
                server.start()?;
            } else if stopped == "start" {
                server.start()?;
            }
            fs::remove_file(&mark).map_err(at(&mark))?;
            Ok(())
        })();
        restarted.map_err(|error| {
            format!(
                "the installation is complete, but the database does not run its programs yet; \
                 run the same command again: {error}"
            )
            .into()
        })
    }

    async fn advance(
        &self,
        session: &mut Session,
        candidate: &Path,
        checksum: &str,
    ) -> Result<String> {
        self.broken(&self.previous())?;
        if self.previous().join("switch").exists() {
            let undone = match self.own_record(session, &self.previous())? {
                Some(record) => session.databases.exists(&session.undone(&record)?).await?,
                None => false,
            };
            if undone || !session.databases.is_open(&session.live).await? {
                return Err("a rollback is unfinished; run psyche rollback first".into());
            }
            // It was given up before it moved anything. `settle` removes its
            // restored copies.
            let mark = self.previous().join("switch");
            fs::remove_file(&mark).map_err(at(&mark))?;
            sync(&self.previous())?;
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
        let files = psys::files::store(&self.settings.data).map_err(|e| e.1)?;
        let mut trial = self.client(session, rehearsal).await?;
        sets.clear(&mut trial).await?;
        reached();
        let mut source = self.client(session, &session.live).await?;
        offline(&source).await?;
        let schema = schema(&source).await?;
        let set = sets
            .upgrade(&mut source, &mut trial, &files, |set| {
                self.stage(&Record {
                    installed: self.installed.clone(),
                    database: session.live.clone(),
                    set: set.into(),
                    from: from.into(),
                    to: to.into(),
                    schema,
                })
                .and_then(|()| self.plan_restart())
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
        self.tidy(session).await?;
        let Some(record) = self.own_record(session, &next)? else {
            self.drop_next(session).await?;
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
        if let Err(changed) = self.broken(&next) {
            self.promote(session).await?;
            return Err(changed);
        }
        let output = self
            .other(&self.installed, &["migrate"])?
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
        write(&next.join("broken"), cause.as_bytes())?;
        self.promote(session).await?;
        Err(Changed(cause).into())
    }

    fn broken(&self, folder: &Path) -> Result<()> {
        match text(&folder.join("broken"))? {
            Some(cause) => Err(Changed(cause).into()),
            None => Ok(()),
        }
    }

    /// Copies of an abandoned attempt still hold what may since be withdrawn.
    async fn tidy(&self, session: &Session) -> Result<()> {
        let previous = self.previous();
        if previous.join("switch").exists() {
            return Ok(());
        }
        session.databases.remove(&session.own("restored")).await?;
        if let Some(record) = self.own_record(session, &previous)? {
            discard(&self.data("restored", &record)?)?;
        }
        Ok(())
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

    pub async fn rollback(mut self) -> Result<String> {
        self.locate(true)?;
        let _lock = self.lock()?;
        self.adopt()?;
        let mut session = self.open().await?;
        {
            let _state = self.settings.lock()?;
            match self.settle(&mut session).await {
                Err(error) if error.is::<Changed>() => {}
                result => drop(result?),
            }
        }
        if record(&self.previous())?.is_none() && self.restart_mark().exists() {
            self.restart(session)?;
            return Ok(
                "no update is left to take back; the database runs the installed \
                       programs"
                    .into(),
            );
        }
        let kept = self.back(&mut session).await?;
        self.restart(session)?;
        Ok(format!(
            "the earlier version and its data are back in {}. {kept}",
            self.installed.display()
        ))
    }

    /// Returns what a person has to know about the replaced state.
    async fn back(&self, session: &mut Session) -> Result<String> {
        discard(&self.settings.state.join("retired"))?;
        let previous = self.previous();
        let record = self
            .own_record(session, &previous)?
            .ok_or("there is no update to take back")?;
        let undone = session.undone(&record)?;
        if !session.databases.exists(&undone).await? {
            let current = digest(&self.installed)?;
            if current != record.from && current != record.to {
                return Err("the installed executable is not the one from the last update".into());
            }
            if !self.ready(session, &record).await? {
                self.restore(session, &record).await?;
                if self.restored(session)?.is_none() {
                    return Err(MISSED.into());
                }
            }
            let _state = self.settings.lock()?;
            self.plan_restart()?;
            self.switch(session, &record, &undone).await?;
        }
        session.databases.remove(&session.own("previous")).await?;
        reached();
        let skipped = text(&previous.join("skipped"))?.unwrap_or_default();
        let retired = self.settings.state.join("retired");
        rename(&previous, &retired)?;
        sync(&self.settings.state)?;
        discard(&retired)?;
        let mut kept = format!("database {undone}");
        for aside in self.asides(&record)?.0 {
            kept.push_str(&format!(" and folder {}", aside.display()));
        }
        let mut reply = format!(
            "The newer state is kept in {kept}. \
             Run psyche restore inspect to see which permissions and dates changed"
        );
        if !skipped.is_empty() {
            reply.push_str(&format!(
                ". These database settings could not be copied, set them again: {skipped}"
            ));
        }
        Ok(reply)
    }

    /// The marker, if the restored copy still includes every withdrawal.
    fn restored(&self, session: &Session) -> Result<Option<String>> {
        let head = session.log.last_change()?.to_string();
        Ok(text(&self.previous().join("switch"))?.filter(|mark| *mark == head))
    }

    /// Whether an earlier attempt left a restore to continue with. A person can
    /// have removed its unfamiliar database or folder in the meantime.
    async fn ready(&self, session: &Session, record: &Record) -> Result<bool> {
        Ok(self.restored(session)?.is_some()
            && session.databases.exists(&session.own("restored")).await?
            && (self.data("restored", record)?.exists()
                || !session.databases.is_open(&session.live).await?
                    && self.data("undone", record)?.exists()
                    && self.settings.data.exists()))
    }

    /// Only the earlier version knows its own schema, so it restores the set.
    async fn restore(&self, session: &mut Session, record: &Record) -> Result<()> {
        let data = &self.settings.data;
        if let (Ok(live), Some(Ok(parent))) = (
            data.metadata(),
            data.parent().map(|parent| parent.metadata()),
        ) && live.dev() != parent.dev()
        {
            return Err("the data folder is a mount point and cannot be replaced".into());
        }
        let earlier = self.previous().join("psyche");
        if digest(&earlier)? != record.from {
            return Err(at(&earlier)("does not match the recorded checksum").into());
        }
        let mark = self.previous().join("switch");
        if mark.exists() {
            write(&mark, b"")?;
        }
        let dest = self.data("restored", record)?;
        discard(&dest)?;
        let restored = session.own("restored");
        session
            .databases
            .copy(&session.own("previous"), &restored)
            .await
            .map_err(in_use)?;
        reached();
        // Taken before the restore, so an event during or right after it counts
        // as missed even when the restore did include it.
        let head = session.log.last_change()?.to_string();
        let folder = dest.to_str().ok_or("data must be a UTF-8 path")?;
        let output = self
            .other(&earlier, &["restore", &record.set, folder])?
            // The previous version stages into a private copy. The live
            // database can already be closed by an interrupted switch.
            // switch() drains it and rechecks the ledger before activation.
            .env_remove(SETTING)
            .env(STORAGE, FILE)
            .env("PSYCHE_TARGET_POSTGRES", session.source.beside(&restored))
            .output()
            .map_err(at(&earlier))?;
        reached();
        if !output.status.success() {
            return Err(format!(
                "cannot restore the earlier data: {}",
                last_line(&output.stderr)
            )
            .into());
        }
        let skipped = session
            .databases
            .copy_rules(&session.live, &restored)
            .await?;
        write(
            &self.previous().join("skipped"),
            skipped.join(", ").as_bytes(),
        )?;
        write(&mark, head.as_bytes())
    }

    /// Nobody can connect to the live database until all three are switched, so
    /// nothing can use a mixture, whether or not the versions share a schema.
    async fn switch(&self, session: &mut Session, record: &Record, undone: &str) -> Result<()> {
        // It stays closed from the first move on, so an open one means that
        // nothing has been moved yet.
        let untouched = session.databases.is_open(&session.live).await?;
        session
            .databases
            .close(&session.live)
            .await
            .map_err(in_use)?;
        reached();
        // A client can have withdrawn something before it left.
        let checked = match self.restored(session) {
            Ok(Some(_)) => Ok(()),
            Ok(None) => Err(MISSED.into()),
            Err(error) => Err(error),
        };
        if checked.is_err() && untouched {
            session.databases.reopen(&session.live).await?;
        }
        checked?;
        if let Err(error) = self.switch_data(record) {
            if untouched && self.data("restored", record)?.exists() && self.settings.data.exists() {
                session.databases.reopen(&session.live).await?;
            }
            return Err(error);
        }
        if digest(&self.installed)? == record.to {
            update::install(
                &self.installed,
                &self.previous().join("psyche"),
                &record.from,
            )?;
            reached();
        }
        let expected = self.restored(session)?;
        let log = session.log.clone();
        let restored = session.own("restored");
        session
            .databases
            .switch(&session.live, &restored, undone, || {
                match (expected, log.last_change()?.to_string()) {
                    (Some(mark), head) if mark == head => Ok(()),
                    _ => Err(Error::Mismatch(MISSED.into())),
                }
            })
            .await
            .map_err(in_use)?;
        reached();
        Ok(())
    }

    /// Data folders that were set aside, and a free name for one more. The first
    /// is the undone state. Any other is the restored copy of an attempt that
    /// has since missed an event, with whatever was added to it.
    fn asides(&self, record: &Record) -> Result<(Vec<PathBuf>, PathBuf)> {
        let mut found = Vec::new();
        let mut next = self.data("undone", record)?;
        while next.exists() {
            found.push(next);
            next = self.data(&format!("interrupted{}", found.len()), record)?;
        }
        Ok((found, next))
    }

    fn switch_data(&self, record: &Record) -> Result<()> {
        let data = &self.settings.data;
        let dest = self.data("restored", record)?;
        if !dest.exists() {
            return Ok(());
        }
        if data.exists() {
            rename(data, &self.asides(record)?.1)?;
        }
        rename(&dest, data)?;
        sync(data.parent().ok_or("missing data folder")?)?;
        Ok(())
    }
}

fn in_use(error: Error) -> Box<dyn std::error::Error> {
    match error {
        Error::Busy => "database in use; stop other clients first".into(),
        Error::Database(error) if error.code() == Some(&SqlState::INSUFFICIENT_PRIVILEGE) => {
            "the database role must own the database and be allowed to create databases".into()
        }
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
    use crate::update::tests::{crash_at, seal};
    use psys_storage::server::{Lease, Server};
    use std::{env, os::unix::fs::PermissionsExt, thread};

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

    /// These tests end Psyche, not the computer, so PostgreSQL need not wait for
    /// the disk. That wait would be most of the time they take.
    fn running(folder: &Path) -> (Server, Lease) {
        let programs = PathBuf::from(env::var_os("PSYCHE_POSTGRES_PROGRAMS").unwrap());
        let server = Server::new(&programs, folder).unwrap();
        let lease = server.lease().unwrap();
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let admin = connect(Database::config(&server.connection("postgres")).unwrap());
            let admin = admin.await.unwrap();
            for change in ["ALTER SYSTEM SET fsync=off", "SELECT pg_reload_conf()"] {
                admin.batch_execute(change).await.unwrap();
            }
        });
        (server, lease)
    }

    /// An unpacked archive in place of the program, with a helper beside it.
    fn archive(folder: &Path, version: &str) {
        fs::create_dir_all(folder.join("parts")).unwrap();
        program(&folder.join("psyche"), version);
        fs::write(folder.join("parts/mark"), version).unwrap();
        seal(folder);
    }

    impl Fixture {
        fn new(server: &Server, name: &str) -> Self {
            Self::of(server, name, program)
        }

        fn of(server: &Server, name: &str, install: fn(&Path, &str)) -> Self {
            let folder = tempfile::tempdir().unwrap();
            let root = folder.path();
            for path in ["bin", "state", "ledger", "sets", "live/data"] {
                fs::create_dir_all(root.join(path)).unwrap();
            }
            fs::write(root.join("live/data/version"), "live").unwrap();
            install(&root.join("bin/psyche"), "PSYCHE_EARLIER");
            install(&root.join("later"), "PSYCHE_LATER");
            let text = serde_json::json!({
                "backups":root.join("sets"),"ledger":root.join("ledger"),
                "state":root.join("state"),"data":root.join("live/data"),
                "sessions":root.join("live/data/sessions"),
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
                let out = release
                    .other(&release.installed, args)
                    .unwrap()
                    .output()
                    .unwrap();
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

        /// A rollback that restores, but then finds someone connected.
        fn refused_rollback(&self) {
            let connected = tokio::runtime::Runtime::new().unwrap();
            let _client = connected.block_on(self.client());
            assert!(self.rollback().unwrap_err().contains("in use"));
        }

        fn release_of(&self, installed: &Path) -> Release<'_> {
            Release {
                installed: installed.into(),
                ..self.release()
            }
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
            // An archive that is only partly replaced has no checksum.
            let installed = self.release().installed;
            digest(&installed).unwrap();
            let installed = fs::read_to_string(super::program(&installed)).unwrap();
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
                // `tests/update.sh` gives the later version one more migration.
                let ours = psys_storage::schema::versions().len();
                assert_eq!(schema as usize > ours, changed, "half-migrated");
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
                        include_str!("../../../crates/storage/migrations/withdraw.sql"),
                        &[&1_i64, &"regret"],
                    )
                    .await
            })
            .unwrap();
        }

        fn forget_in_ledger(&self) {
            let log = self.settings.ledger().unwrap();
            log.withdraw(&log.id().to_string(), "lab", "regret")
                .unwrap();
        }

        /// Databases of this installation beside the live one.
        fn beside(&self) -> Vec<String> {
            let ledger = self.settings.ledger().unwrap().id().simple().to_string();
            self.block_on(async {
                self.client()
                    .await
                    .query(
                        "SELECT datname::text FROM pg_database
                         WHERE strpos(datname,$1)>0 AND datname NOT LIKE 'psyche_undone_%'",
                        &[&ledger],
                    )
                    .await
                    .unwrap()
                    .iter()
                    .map(|row| row.get(0))
                    .collect()
            })
        }

        fn is_open(&self) -> bool {
            self.block_on(connect(Database::config(&self.address).unwrap()))
                .is_ok()
        }

        fn leftovers(&self) -> Vec<String> {
            fs::read_dir(&self.settings.state)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .filter(|name| name != "checkpoint" && name != "previous")
                .collect()
        }
    }

    #[test]
    #[ignore = "run tests/update.sh, which builds the later version"]
    fn a_version_that_breaks_after_migrating_is_taken_back_at_any_step() {
        every_step(|server, step| {
            let f = Fixture::new(server, &format!("broken_{step}"));
            f.sql(&format!(
                "CREATE TEXT SEARCH CONFIGURATION public.mine (COPY=simple);
                 ALTER DATABASE broken_{step} SET default_text_search_config='public.mine'"
            ));
            let later = f.folder.path().join("later");
            fs::write(
                &later,
                format!(
                    "#!/bin/sh\n'{}' \"$@\" || exit 1\n[ \"$1\" != migrate ]\n",
                    env::var("PSYCHE_LATER").unwrap()
                ),
            )
            .unwrap();
            let interrupted = match crash_at(step, || f.update()) {
                None => true,
                Some(result) => {
                    let error = result.unwrap_err();
                    assert!(error.contains("are back"), "{error}");
                    assert!(error.contains("default_text_search_config"), "{error}");
                    false
                }
            };
            // A rerun takes it back, or finds it taken back and tries again.
            if interrupted {
                let again = f.update();
                assert!(
                    again.as_ref().is_err_and(|e| e.contains("are back")),
                    "step {step}: {again:?}"
                );
            }
            assert_eq!(f.found(), EARLIER, "step {step}");
            assert_eq!(f.messages(), ["forgotten", "intact"]);
            assert!(f.beside().is_empty(), "step {step}: {:?}", f.beside());
            interrupted
        });
    }

    #[test]
    #[ignore = "run tests/update.sh, which builds the later version"]
    fn another_database_is_refused_and_access_rules_survive() {
        let folder = tempfile::tempdir().unwrap();
        let (server, _lease) = running(folder.path());
        let mut f = Fixture::new(&server, "ruled");
        f.sql(
            "CREATE ROLE stranger LOGIN; CREATE ROLE friend LOGIN;
             REVOKE ALL ON DATABASE ruled FROM PUBLIC;
             GRANT CONNECT ON DATABASE ruled TO friend WITH GRANT OPTION;
             ALTER DATABASE ruled CONNECTION LIMIT 5;
             ALTER DATABASE ruled SET search_path = \"$user\", 'Odd name', public;
             ALTER DATABASE ruled SET app.words = 'a=b, c';
             ALTER ROLE friend IN DATABASE ruled SET statement_timeout = '7s';",
        );
        let rules = |f: &Fixture| -> Vec<String> {
            f.block_on(async {
                f.client()
                    .await
                    .query(
                        "SELECT concat_ws('|', datconnlimit, pg_get_userbyid(datdba),
                            (SELECT string_agg(a::text, ',' ORDER BY a::text)
                             FROM unnest(datacl) a),
                            (SELECT string_agg(setrole::regrole || setconfig::text, ','
                                               ORDER BY setrole)
                             FROM pg_db_role_setting WHERE setdatabase=d.oid))
                         FROM pg_database d WHERE datname='ruled'",
                        &[],
                    )
                    .await
                    .unwrap()
                    .iter()
                    .map(|row| row.get(0))
                    .collect()
            })
        };
        let before = rules(&f);
        f.update().unwrap();

        // Neither a stranger's database nor a copy of this one may be used.
        f.block_on(server.create("payroll")).unwrap();
        let own = std::mem::replace(&mut f.address, server.connection("payroll"));
        f.sql("CREATE TABLE salaries AS SELECT 1 AS n");
        assert_eq!(f.rollback().unwrap_err(), FOREIGN);
        assert_eq!(f.update().unwrap_err(), FOREIGN);
        f.sql("TABLE salaries");
        f.address = server.connection("postgres");
        f.sql("CREATE DATABASE twin TEMPLATE ruled");
        f.address = server.connection("twin");
        assert_eq!(f.rollback().unwrap_err(), FOREIGN);
        f.address = own;

        f.rollback().unwrap();
        assert_eq!(f.found(), EARLIER);
        assert_eq!(rules(&f), before);
    }

    #[test]
    #[ignore = "run tests/update.sh, which builds the later version"]
    fn a_withdrawal_right_after_the_restore_is_not_missed() {
        let folder = tempfile::tempdir().unwrap();
        let (server, _lease) = running(folder.path());
        let f = Fixture::new(&server, "late");
        // This program restores, then waits before it reports success.
        let (pause, restored) = (folder.path().join("pause"), folder.path().join("restored"));
        fs::write(
            f.release().installed,
            format!(
                "#!/bin/sh\n'{}' \"$@\" || exit 1\n[ \"$1\" = restore ] || exit 0\n\
                 touch '{}'\nwhile [ -e '{}' ]; do sleep 0.02; done\n",
                env::var("PSYCHE_EARLIER").unwrap(),
                restored.display(),
                pause.display()
            ),
        )
        .unwrap();
        f.update().unwrap();
        fs::write(&pause, "").unwrap();
        thread::scope(|scope| {
            let rollback = scope.spawn(|| f.rollback());
            while !restored.exists() {
                assert!(!rollback.is_finished(), "never restored");
                thread::sleep(std::time::Duration::from_millis(10));
            }
            f.forget();
            fs::remove_file(&pause).unwrap();
            assert_eq!(rollback.join().unwrap().unwrap_err(), MISSED);
        });
        assert_eq!(f.found(), LATER, "nothing was switched");
        f.rollback().unwrap();
        assert_eq!(f.found().1, EARLIER.1);
        assert_eq!(f.messages(), ["intact"]);
    }

    #[test]
    #[ignore = "run tests/update.sh, which builds the later version"]
    fn a_rollback_recovers_from_an_event_and_a_crash_at_every_step() {
        let folder = tempfile::tempdir().unwrap();
        let (server, _lease) = running(folder.path());
        let f = Fixture::new(&server, "unlucky");
        f.update().unwrap();
        let sets = f.folder.path().join("sets");
        let log = f.settings.ledger().unwrap();
        for step in 0.. {
            assert!(step < 100, "never finished");
            log.withdraw(&log.id().to_string(), "lab", &format!("event {step}"))
                .unwrap();
            if !f.is_open() {
                // The next restore fails. That must not lock everyone out.
                fs::rename(&sets, sets.with_extension("away")).unwrap();
                f.rollback().unwrap_err();
                fs::rename(sets.with_extension("away"), &sets).unwrap();
            }
            if let Some(result) = crash_at(step, || f.rollback()) {
                if let Err(cause) = result {
                    assert_eq!(cause, "there is no update to take back");
                }
                break;
            }
        }
        assert_eq!(f.found(), EARLIER);
        assert_eq!(f.messages(), ["forgotten", "intact"]);
        assert!(f.beside().is_empty(), "{:?}", f.beside());
        assert!(f.leftovers().is_empty(), "{:?}", f.leftovers());
        let asides = fs::read_dir(f.folder.path().join("live")).unwrap().count();
        assert!(
            asides > 4,
            "only {asides} folders, nothing was missed twice"
        );
    }

    #[test]
    #[ignore = "run tests/update.sh, which builds the later version"]
    fn another_copy_of_the_program_takes_the_installed_one_back() {
        let folder = tempfile::tempdir().unwrap();
        let (server, _lease) = running(folder.path());
        let f = Fixture::new(&server, "copied");
        // A setting that means something only inside this database.
        f.sql(
            "CREATE TEXT SEARCH CONFIGURATION public.mine (COPY=simple);
             ALTER DATABASE copied SET default_text_search_config='public.mine'",
        );
        // What a killed backup and a killed restore to somewhere else leave
        // behind, and a folder that is not ours.
        let sets = f.folder.path().join("sets");
        let ledger = f.settings.ledger().unwrap().id().simple().to_string();
        let elsewhere = f.folder.path().join(format!(".stage-{ledger}-first"));
        fs::create_dir_all(elsewhere.join("data")).unwrap();
        let note = sets.join(".restoring-1");
        fs::write(&note, format!("{}\n", elsewhere.display())).unwrap();
        let killed = sets.join(".stage-67e55044-10b1-426f-9247-bb680e5fe0c8");
        fs::create_dir_all(killed.join("set")).unwrap();
        fs::create_dir(sets.join(".stage-mine")).unwrap();
        f.update().unwrap();
        assert!(!killed.exists() && sets.join(".stage-mine").exists());
        assert!(!elsewhere.exists() && !note.exists());

        let copy = || f.release_of(&f.release().previous().join("psyche"));
        let later = f.folder.path().join("later");
        let sum = digest(&later).unwrap();
        let refused = f.block_on(copy().update(&later, &sum)).unwrap_err();
        assert!(refused.to_string().contains("use that one"), "{refused}");

        // The review of a restore that did not go live is no review.
        f.refused_rollback();
        let log = f.settings.ledger().unwrap();
        log.confirm(log.pending_review().unwrap().unwrap()).unwrap();

        let reply = f.block_on(copy().rollback()).unwrap();
        assert!(reply.contains("default_text_search_config"), "{reply}");
        // Two installations on one server can have a set of the same time.
        let undone = format!("psyche_undone_{}_", log.id().simple());
        assert!(reply.contains(&undone), "{reply}");
        assert_eq!(f.found(), EARLIER);
        assert!(log.pending_review().unwrap().is_some());
    }

    #[test]
    #[ignore = "run tests/update.sh, which builds the later version"]
    fn a_moved_installation_is_found_and_nobody_elses_is_touched() {
        let folder = tempfile::tempdir().unwrap();
        let (server, _lease) = running(folder.path());
        // The live database can also be the one every server starts with.
        let f = Fixture::new(&server, "postgres");
        f.update().unwrap();
        let (old, new) = (f.folder.path().join("bin"), f.folder.path().join("bin2"));
        fs::rename(&old, &new).unwrap();
        let moved = new.join("psyche");
        let saved = f.release().previous().join("psyche");
        let earlier = f.folder.path().join("download");
        fs::copy(&saved, &earlier).unwrap();

        // None of these can tell where the installed program is.
        for copy in [&saved, &earlier] {
            let error = f.block_on(f.release_of(copy).rollback()).unwrap_err();
            assert!(error.to_string().contains("the installed program"));
        }
        // Another installation of the same version now has the old place.
        fs::create_dir(&old).unwrap();
        fs::copy(&moved, old.join("psyche")).unwrap();
        for step in 0.. {
            if let Some(result) = crash_at(step, || {
                f.block_on(f.release_of(&moved).rollback())
                    .map_err(|e| e.to_string())
            }) {
                if let Err(cause) = result {
                    assert_eq!(cause, "there is no update to take back");
                }
                break;
            }
        }
        assert_eq!(digest(&moved).unwrap(), digest(&earlier).unwrap());
        assert_ne!(
            digest(&old.join("psyche")).unwrap(),
            digest(&moved).unwrap()
        );
        fs::remove_dir_all(&old).unwrap();
        fs::rename(&new, &old).unwrap();
        assert_eq!(f.found(), EARLIER);
        assert_eq!(f.messages(), ["forgotten", "intact"]);
    }

    #[test]
    #[ignore = "run tests/update.sh, which builds the later version"]
    fn a_rollback_given_up_or_disturbed_does_not_block_anything() {
        let folder = tempfile::tempdir().unwrap();
        let (server, _lease) = running(folder.path());
        let mut f = Fixture::new(&server, "disturbed");
        let live = f.folder.path().join("live");
        let restored = || {
            fs::read_dir(&live)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .find(|path| path.to_str().unwrap().contains(".restored-"))
        };
        f.update().unwrap();

        // The person carries on, and rotation removes the set.
        f.refused_rollback();
        let sets = f.folder.path().join("sets");
        fs::rename(&sets, sets.with_extension("away")).unwrap();
        fs::create_dir(&sets).unwrap();
        assert_eq!(f.update().unwrap(), "this version is already installed");
        assert!(restored().is_none());
        assert_eq!(f.beside().len(), 1, "only the way back: {:?}", f.beside());
        fs::remove_dir(&sets).unwrap();
        fs::rename(sets.with_extension("away"), &sets).unwrap();

        // The last client is still writing to the ledger when it leaves.
        f.refused_rollback();
        let log = File::open(f.folder.path().join("ledger/recovery.log")).unwrap();
        thread::scope(|scope| {
            let connected = tokio::runtime::Runtime::new().unwrap();
            let client = connected.block_on(f.client());
            let rollback = scope.spawn(|| f.rollback());
            while f.is_open() {
                assert!(!rollback.is_finished(), "never closed");
                thread::sleep(std::time::Duration::from_millis(20));
            }
            log.lock().unwrap();
            drop(client);
            connected.shutdown_background();
            rollback.join().unwrap().unwrap_err();
            log.unlock().unwrap();
        });
        assert_eq!(f.found(), LATER, "open and untouched");

        // Unfamiliar copies are tempting to remove.
        fs::remove_dir_all(restored().unwrap()).unwrap();
        f.refused_rollback();
        assert!(restored().is_some());
        let copy = f.beside().into_iter().find(|n| n.contains("restored"));
        f.address = server.connection("postgres");
        f.sql(&format!("DROP DATABASE {}", copy.unwrap()));
        f.address = server.connection("disturbed");
        f.rollback().unwrap();
        assert_eq!(f.found(), EARLIER);
        assert_eq!(f.messages(), ["forgotten", "intact"]);
        assert!(!live.join("data/version").exists(), "the restored folder");
    }

    fn every_step(check: impl Fn(&Server, usize) -> bool + Sync) {
        let folder = tempfile::tempdir().unwrap();
        let (server, _lease) = running(folder.path());
        let steps = crate::update::tests::every_step(|step| check(&server, step));
        assert!(steps > 20, "only {steps} steps were interrupted");
    }

    const EARLIER: (bool, bool) = (false, false);
    const LATER: (bool, bool) = (true, true);

    #[test]
    #[ignore = "run tests/update.sh, which builds the later version"]
    fn an_update_without_a_backup_changes_nothing() {
        let folder = tempfile::tempdir().unwrap();
        let (server, _lease) = running(folder.path());
        for (name, install) in [("alone", program as fn(&Path, &str)), ("whole", archive)] {
            let f = Fixture::of(&server, name, install);
            let sets = f.folder.path().join("sets");
            let allow = |mode| fs::set_permissions(&sets, fs::Permissions::from_mode(mode));
            allow(0o500).unwrap();
            let refused = f.update();
            allow(0o700).unwrap();
            assert!(refused.is_err(), "{refused:?}");
            assert_eq!(f.found(), EARLIER);
            assert_eq!(f.messages(), ["forgotten", "intact"]);
            assert!(f.beside().is_empty(), "{:?}", f.beside());
            assert!(f.leftovers().is_empty(), "{:?}", f.leftovers());
            f.update().unwrap();
            assert_eq!(f.found(), LATER);
        }
    }

    #[test]
    #[ignore = "run tests/update.sh, which builds the later version"]
    fn an_update_interrupted_at_any_step_is_finished_or_taken_back() {
        interrupted_updates(program);
    }

    #[test]
    #[ignore = "run tests/update.sh, which builds the later version"]
    fn an_archive_update_interrupted_at_any_step_is_finished_or_taken_back() {
        interrupted_updates(archive);
    }

    fn interrupted_updates(install: fn(&Path, &str)) {
        every_step(|server, step| {
            let f = Fixture::of(server, &format!("update_{step}"), install);
            let interrupted = crash_at(step, || f.update().unwrap()).is_none();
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
            assert!(f.beside().is_empty(), "step {step}: {:?}", f.beside());
            interrupted
        });
    }

    #[test]
    #[ignore = "run tests/update.sh, which builds the later version"]
    fn a_rollback_interrupted_at_any_step_finishes_without_forgotten_words() {
        interrupted_rollbacks(program);
    }

    #[test]
    #[ignore = "run tests/update.sh, which builds the later version"]
    fn an_archive_rollback_interrupted_at_any_step_finishes_without_forgotten_words() {
        interrupted_rollbacks(archive);
    }

    fn interrupted_rollbacks(install: fn(&Path, &str)) {
        every_step(|server, step| {
            let f = Fixture::of(server, &format!("rollback_{step}"), install);
            f.update().unwrap();
            f.sql("UPDATE lab.chat SET message='changed later' WHERE source='keep'");
            let interrupted = crash_at(step, || f.rollback().unwrap()).is_none();
            // The person forgets something before anyone continues. A closed
            // database can miss it, but never what is only in the ledger. New
            // files must survive as well, wherever the interruption left them.
            if f.is_open() {
                f.forget();
            } else {
                f.forget_in_ledger();
            }
            fs::create_dir_all(&f.settings.data).unwrap();
            fs::write(f.settings.data.join("new"), "new").unwrap();
            match f.rollback() {
                Ok(_) => {}
                Err(cause) => {
                    assert_eq!(cause, "there is no update to take back", "step {step}");
                }
            }
            assert_eq!(f.found(), EARLIER, "step {step}");
            assert_eq!(f.messages(), ["intact"], "step {step}");
            assert!(!f.settings.data.join("version").exists());
            let folders: Vec<_> = fs::read_dir(f.folder.path().join("live"))
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .collect();
            for kept in ["version", "new"] {
                let found = folders.iter().any(|folder| folder.join(kept).exists());
                assert!(found, "step {step}: lost {kept}");
            }
            assert!(f.beside().is_empty(), "step {step}: {:?}", f.beside());
            f.rollback().unwrap_err();
            assert!(f.leftovers().is_empty(), "{:?}", f.leftovers());
            interrupted
        });
    }
}
