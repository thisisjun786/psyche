// SPDX-License-Identifier: AGPL-3.0-only
//! Capture journals and their validated companion files under one lock.
//! Never walk the operator's entire home.
use crate::live::budget_name;
use crate::{cli::Exit, program::Failure, seat};
use psys_kit::exclusions;
use psys_ledger_pg::Journal;
use psys_model::budget::Snapshot as BudgetSnapshot;
use psys_session_journal::{JournalBackup, OriginalsBackup, backup_originals, restore_originals};
use psys_storage::recovery::{Error, Sessions};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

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
    #[serde(default)]
    budgets: BTreeMap<String, BudgetSnapshot>,
    rules: BTreeMap<String, String>,
    /// The conversations are in the tables of the same set. What stands beside
    /// them in this folder is here, and no journal has to name it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    database: bool,
    /// Attached files of conversations in the database.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    originals: Vec<OriginalsBackup>,
}

fn invalid() -> Error {
    Error::Mismatch("session journals".into())
}

fn budget_error() -> Error {
    Error::Mismatch("session budget ledger".into())
}

fn is_budget(name: &str) -> bool {
    let digest = name.strip_prefix("budget-");
    digest
        .and_then(|name| name.strip_suffix(".ledger"))
        .is_some_and(valid_owner)
}

fn budget_files(
    dir: &Path,
    journals: &[JournalBackup],
    database: bool,
) -> Result<BTreeMap<String, BudgetSnapshot>, Error> {
    let mut names = BTreeSet::new();
    for journal in journals {
        names.insert(budget_name(&journal.key().map_err(|_| invalid())?));
    }
    if database {
        for entry in fs::read_dir(dir)? {
            names.extend(entry?.file_name().into_string().ok());
        }
        names.retain(|name| is_budget(name));
    }
    let mut budgets = BTreeMap::new();
    for name in names {
        let path = dir.join(&name);
        // A fork that has never been run has no ledger yet.
        let meta = match path.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            result => result?,
        };
        if !meta.is_file() || meta.nlink() != 1 {
            return Err(budget_error());
        }
        let file = File::open(path)?;
        file.try_lock().map_err(|_| Error::Busy)?;
        let opened = file.metadata()?;
        if (meta.dev(), meta.ino()) != (opened.dev(), opened.ino()) {
            return Err(budget_error());
        }
        match BudgetSnapshot::read(io::BufReader::new(file)) {
            Ok(snapshot) => {
                budgets.insert(name, snapshot);
            }
            // No journal here names those of conversations in the database, so
            // one that cannot be read may hold what one of them spent.
            Err(_) => return Err(budget_error()),
        }
    }
    Ok(budgets)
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
        Ok(())
    }

    fn parse(bytes: &[u8]) -> Result<Self, Error> {
        let backup: Self = serde_json::from_slice(bytes).map_err(|_| invalid())?;
        backup.check()?;
        Ok(backup)
    }
}

impl Sessions for RecoverySessions {
    fn lock(&self) -> Result<Box<dyn Send>, Error> {
        fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&self.path)?;
        if !self.path.symlink_metadata()?.is_dir() {
            return Err(invalid());
        }
        let dir = File::open(&self.path)?;
        dir.try_lock().map_err(|e| match e {
            fs::TryLockError::WouldBlock => Error::Busy,
            fs::TryLockError::Error(e) => Error::Io(e),
        })?;
        Ok(Box::new(dir))
    }

    fn capture(&self) -> Result<(Vec<u8>, Box<dyn Send>), Error> {
        let guard = self.lock()?;
        ready(&self.path).map_err(|_| Error::Busy)?;
        let file = self.path.join("engines.json");
        if file.try_exists()? {
            regular(&file)?;
            if psys_runtime::drive::seat::FileSeat::has_state(file).map_err(|_| invalid())? {
                return Err(Error::Mismatch(
                    "migrate file engine state before backup".into(),
                ));
            }
        }
        let marker = self.path.join(seat::MARKER);
        let binding = seat::binding(&marker).map_err(|_| invalid())?;
        if binding.is_some() {
            regular(&marker)?;
        }
        let journals = psys_session_journal::Sessions::at(&self.path)
            .backup_journals()
            .map_err(|_| invalid())?;
        // A bound folder moves its journals into the database at the first opening.
        let database = binding.is_some();
        let backup = Backup {
            binding: binding.map(|j| (j.id, j.token)),
            rules: rules(&self.path)?,
            budgets: budget_files(&self.path, &journals, database)?,
            journals,
            database,
            originals: match database {
                true => backup_originals(&self.path).map_err(|_| invalid())?,
                false => vec![],
            },
        };
        backup.check()?;
        Ok((serde_json::to_vec(&backup).map_err(|_| invalid())?, guard))
    }

    fn binding(&self, bytes: &[u8]) -> Result<Option<(String, String)>, Error> {
        Ok(Backup::parse(bytes)?.binding)
    }

    fn restore(
        &self,
        bytes: Option<&[u8]>,
        dest: &Path,
        withdrawals: &[(String, String)],
        policies: &[(String, String, String)],
    ) -> Result<(), Error> {
        let Backup {
            binding,
            journals,
            mut rules,
            budgets,
            database,
            originals,
        } = bytes.map(Backup::parse).transpose()?.unwrap_or_default();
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
        let mut named = BTreeSet::new();
        for journal in &journals {
            named.insert(budget_name(&journal.key().map_err(|_| invalid())?));
        }
        for (name, snapshot) in budgets {
            if !named.contains(&name) && !(database && is_budget(&name)) {
                return Err(budget_error());
            }
            let file = File::options()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(dest.join(name))?;
            let mut writer = io::BufWriter::new(&file);
            snapshot.write_to(&mut writer)?;
            writer.flush()?;
            file.sync_all()?;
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
