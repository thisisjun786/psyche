// SPDX-License-Identifier: AGPL-3.0-only
//! Capture journals and their validated companion files under one lock.
//! Never walk the operator's entire home.
use crate::{
    cli::Exit,
    program::Failure,
    seat::{self, folders},
};
use psys_kit::exclusions;
use psys_ledger_pg::Journal;
use psys_session_journal::{JournalBackup, OriginalsBackup, backup_originals, restore_originals};
use psys_storage::recovery::{Error, Sessions};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Component, Path, PathBuf},
    time::{Duration, Instant},
};

pub use crate::seat::{remember_in, remember_recovery as remember};

pub struct RecoverySessions {
    path: PathBuf,
}

impl RecoverySessions {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Backup {
    binding: Option<(String, String)>,
    journals: Vec<JournalBackup>,
    /// Sets made before 2027-01-02 hold a file of background limits. Nothing reads it any more.
    #[serde(default, skip_serializing)]
    #[expect(dead_code, reason = "an old set must still parse")]
    budgets: serde::de::IgnoredAny,
    rules: BTreeMap<String, String>,
    /// The conversations are in the tables of the same set. What stands beside
    /// them in this folder is here, and no journal has to name it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    database: bool,
    /// Attached files of conversations in the database.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    originals: Vec<OriginalsBackup>,
    /// The other folders that the same database serves.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    beside: Vec<Beside>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Beside {
    /// Its place in the restored data folder.
    at: PathBuf,
    folder: Backup,
}

impl Beside {
    /// Inside the data folder, whatever a set says.
    fn check(&self) -> Result<(), Error> {
        let inside = |part| matches!(part, Component::Normal(_));
        let deep = self.at.components().count() > 1 && self.at.components().all(inside);
        match &self.folder {
            folder if deep && folder.binding.is_some() && folder.beside.is_empty() => Ok(()),
            _ => Err(invalid()),
        }
    }
}

fn invalid() -> Error {
    Error::Mismatch("session journals".into())
}

fn policy_error() -> Error {
    Error::Mismatch("session exclusion rules".into())
}

// Publication renames the destination before committing the database.
// Neither offline readers nor the normal seat may open a pending copy.
pub(crate) fn ready(dir: &Path) -> Result<(), Failure> {
    match dir.join("../.psyche-restore-pending").symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        _ => Err(Failure::new(
            Exit::Session,
            "session restore pending; run restore again",
        )),
    }
}

fn regular(path: &Path) -> Result<fs::Metadata, Error> {
    let file = path.symlink_metadata()?;
    if !file.is_file() || file.nlink() != 1 {
        return Err(invalid());
    }
    Ok(file)
}

fn valid_owner(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Hold the lock that [`exclusions::Exclusions`] takes for a change, which is brief.
fn still(path: &Path) -> Result<File, Error> {
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match lock.try_lock_shared() {
            Ok(()) => return Ok(lock),
            Err(fs::TryLockError::Error(error)) => return Err(error.into()),
            Err(fs::TryLockError::WouldBlock) if Instant::now() >= deadline => {
                return Err(Error::Busy);
            }
            Err(fs::TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(10)),
        }
    }
}

fn rules(dir: &Path) -> Result<BTreeMap<String, String>, Error> {
    let mut owners = BTreeSet::new();
    for entry in fs::read_dir(dir)? {
        let file = entry?.file_name();
        if let Some(name) = file.to_str().and_then(|s| s.strip_prefix("exclusions-")) {
            let id = name.strip_suffix(".initialized").unwrap_or(name);
            if valid_owner(id) {
                owners.insert(id.to_owned());
            }
        }
    }
    let mut rules = BTreeMap::new();
    for id in owners {
        let folder = dir.join(format!("exclusions-{id}"));
        // An open conversation can be changing them.
        let _still = still(&folder.with_extension("lock"))?;
        let path = folder.join("kinds.json");
        if !folder.symlink_metadata().is_ok_and(|m| m.is_dir())
            || !regular(&folder.with_extension("initialized")).is_ok_and(|m| m.len() == 0)
            || regular(&path).is_err()
        {
            return Err(policy_error());
        }
        // During an interrupted change, snapshot the predecessor. Restore
        // overlays the last committed rules from the independent ledger.
        let previous = folder.join(exclusions::PREVIOUS);
        let path = match previous.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => path,
            Ok(meta) if meta.is_file() && meta.nlink() == 1 => previous,
            _ => return Err(policy_error()),
        };
        let categories =
            exclusions::canonical_rules(&fs::read(path)?).map_err(|_| policy_error())?;
        rules.insert(id, categories);
    }
    Ok(rules)
}

impl Backup {
    fn check(&self) -> Result<(), Error> {
        if self.binding.is_none() && !self.journals.is_empty() {
            return Err(Error::Mismatch("missing PostgreSQL session binding".into()));
        }
        self.beside.iter().try_for_each(Beside::check)
    }

    fn parse(bytes: &[u8]) -> Result<Self, Error> {
        let backup: Self = serde_json::from_slice(bytes).map_err(|_| invalid())?;
        backup.check()?;
        Ok(backup)
    }
}

impl RecoverySessions {
    fn make(&self) -> Result<(), Error> {
        let mut folder = fs::DirBuilder::new();
        Ok(folder.mode(0o700).recursive(true).create(&self.path)?)
    }

    fn hold(&self, alone: bool) -> Result<File, Error> {
        if !self.path.symlink_metadata()?.is_dir() {
            return Err(invalid());
        }
        let dir = File::open(&self.path)?;
        let held = match alone {
            true => dir.try_lock(),
            false => dir.try_lock_shared(),
        };
        held.map_err(|e| match e {
            fs::TryLockError::WouldBlock => Error::Busy,
            fs::TryLockError::Error(e) => Error::Io(e),
        })?;
        Ok(dir)
    }

    /// Conversations in the database go on during a backup. The set takes them from
    /// one snapshot, and what stands in this folder changes only under locks of its
    /// own. A folder without a database is still only files, so it has to be quiet.
    fn guard(&self, alone: bool) -> Result<File, Error> {
        if !alone {
            let shared = self.hold(false)?;
            if seat::connected(&self.path) {
                return Ok(shared);
            }
        }
        self.hold(true)
    }

    /// This folder alone.
    fn folder(&self, alone: bool) -> Result<(Backup, File), Error> {
        let guard = self.guard(alone)?;
        ready(&self.path).map_err(|_| Error::Busy)?;
        let file = self.path.join("engines.json");
        if file.try_exists()? {
            regular(&file)?;
            if psys_runtime::drive::seat::FileSeat::has_state(file).map_err(|_| invalid())? {
                return Err(Error::Mismatch(
                    "the engine records are still in a file; open a conversation once to move them into PostgreSQL".into(),
                ));
            }
        }
        let marker = self.path.join(seat::MARKER);
        let binding = seat::binding(&marker).map_err(|_| invalid())?;
        if binding.is_some() {
            regular(&marker)?;
            if !crate::pieria::reports::book::waiting(&self.path)?.is_empty() {
                return Err(Error::Mismatch(
                    "promised reports or scenarios are still in files; open a conversation once to move them into PostgreSQL".into(),
                ));
            }
        }
        let journals = psys_session_journal::Sessions::at(&self.path)
            .backup_journals()
            .map_err(|_| invalid())?;
        // A bound folder moves its journals into the database at the first opening.
        let database = binding.is_some();
        let backup = Backup {
            binding: binding.map(|j| (j.id, j.token)),
            rules: rules(&self.path)?,
            budgets: serde::de::IgnoredAny,
            journals,
            database,
            originals: match database {
                true => backup_originals(&self.path).map_err(|_| invalid())?,
                false => vec![],
            },
            beside: vec![],
        };
        Ok((backup, guard))
    }
}

impl Sessions for RecoverySessions {
    fn lock(&self) -> Result<Box<dyn Send>, Error> {
        self.make()?;
        Ok(Box::new(self.hold(true)?))
    }

    fn capture(
        &self,
        alone: bool,
        journals: &[(String, String)],
    ) -> Result<(Vec<u8>, Box<dyn Send>), Error> {
        self.make()?;
        let (mut backup, guard) = self.folder(alone)?;
        let mut guards = vec![guard];
        let mut lost: BTreeSet<_> = journals.iter().map(|(id, _)| id).collect();
        if let Some((id, _)) = &backup.binding {
            lost.remove(id);
        }
        for beside in folders::beside(&self.path)? {
            // It can be bound to another database.
            if !journals.contains(&beside.journal) {
                continue;
            }
            let (folder, guard) = match Self::new(beside.path.clone()).folder(alone) {
                // Somebody has just deleted it.
                Err(_) if !beside.path.exists() => continue,
                Err(Error::Mismatch(what)) => {
                    let place = beside.path.display();
                    return Err(Error::Mismatch(format!("{what} ({place})")));
                }
                captured => captured?,
            };
            lost.remove(&beside.journal.0);
            guards.push(guard);
            backup.beside.push(Beside {
                at: beside.at,
                folder,
            });
        }
        if !lost.is_empty() {
            // These can be the conversations of this very folder.
            if backup.binding.is_none() {
                return Err(Error::Mismatch(
                    "sessions and PostgreSQL journal binding".into(),
                ));
            }
            eprintln!(
                "psyche: the database also holds the conversations of {} session folders that are gone or that this home does not know. The backup has the conversations, but not the files in such a folder. Opening a conversation there once adds it",
                lost.len()
            );
        }
        backup.check()?;
        let bytes = serde_json::to_vec(&backup).map_err(|_| invalid())?;
        Ok((bytes, Box::new(guards)))
    }

    fn bindings(&self, bytes: &[u8]) -> Result<Vec<(String, String)>, Error> {
        let Backup {
            binding, beside, ..
        } = Backup::parse(bytes)?;
        let others = beside.into_iter().filter_map(|one| one.folder.binding);
        Ok(binding.into_iter().chain(others).collect())
    }

    fn restore(
        &self,
        bytes: Option<&[u8]>,
        dest: &Path,
        withdrawals: &[(String, String)],
        policies: &[(String, String, String)],
    ) -> Result<(), Error> {
        let mut backup = bytes.map(Backup::parse).transpose()?.unwrap_or_default();
        let beside = std::mem::take(&mut backup.beside);
        // The rules of another folder are no guess for this one.
        let others: BTreeSet<_> = (beside.iter())
            .filter_map(|one| Some(&one.folder.binding.as_ref()?.0))
            .collect();
        let mut policies = policies.to_vec();
        let (theirs, ours): (Vec<_>, Vec<_>) = policies
            .drain(..)
            .partition(|(seat, ..)| others.contains(seat));
        backup.restore(dest, withdrawals, &ours)?;
        let data = dest.parent().ok_or_else(invalid)?;
        for Beside { at, folder } in beside {
            let place = data.join(at);
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(place.parent().ok_or_else(invalid)?)?;
            folder.restore(&place, withdrawals, &theirs)?;
        }
        Ok(())
    }
}

impl Backup {
    fn restore(
        self,
        dest: &Path,
        withdrawals: &[(String, String)],
        policies: &[(String, String, String)],
    ) -> Result<(), Error> {
        let Self {
            binding,
            journals,
            mut rules,
            originals,
            ..
        } = self;
        fs::DirBuilder::new().mode(0o700).create(dest)?;
        // A set may predate the very first journal. Keep later rules for
        // the same owner even then, without inventing a PostgreSQL binding.
        // Refuse ambiguity between independent journals.
        let mut inferred = None;
        for (seat, owner, kinds) in policies {
            if let Some((id, _)) = &binding {
                if seat != id {
                    continue;
                }
            } else if inferred.replace(seat).is_some_and(|old| old != seat) {
                return Err(policy_error());
            }
            rules.insert(owner.clone(), kinds.clone());
        }
        if let Some((id, _)) = &binding {
            let fallen = withdrawals
                .iter()
                .filter(|(seat, _)| seat == id)
                .map(|(_, source)| source.clone())
                .collect();
            psys_session_journal::Sessions::at(dest)
                .restore_journals(journals, &fallen)
                .map_err(|_| invalid())?;
            restore_originals(dest, originals).map_err(|_| invalid())?;
        }
        for (owner, kinds) in rules {
            if !valid_owner(&owner) {
                return Err(policy_error());
            }
            let kinds =
                exclusions::canonical_rules(kinds.as_bytes()).map_err(|_| policy_error())?;
            let folder = dest.join(format!("exclusions-{owner}"));
            fs::DirBuilder::new().mode(0o700).create(&folder)?;
            let mut file = File::options()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(folder.join("kinds.json"))?;
            file.write_all(kinds.as_bytes())?;
            file.sync_all()?;
            File::open(&folder)?.sync_all()?;
            File::create_new(folder.with_extension("initialized"))?.sync_all()?;
        }
        if let Some((id, token)) = binding {
            seat::publish(dest, &Journal { id, token })?;
        }
        File::open(dest)?.sync_all()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
