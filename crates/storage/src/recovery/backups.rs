// SPDX-License-Identifier: AGPL-3.0-only
//! One private directory per installation. A set's timestamp is part of the seal.
use super::{Error, Ledger, Plan, Result, Review, Scratch};
use crate::large_files::{LargeFiles, catalog::Catalog};
use std::{
    fs::{self, File},
    num::{NonZeroU64, NonZeroUsize},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use tokio_postgres::Client;
use uuid::Uuid;

pub struct Backups {
    root: PathBuf,
    directory: File,
    plan: Plan,
    log: Ledger,
    interval: NonZeroU64,
    keep: NonZeroUsize,
}

impl Drop for Backups {
    fn drop(&mut self) {
        // A child being started can hold a copy of the open folder.
        let _ = self.directory.unlock();
    }
}

const RESTORING: &str = ".restoring-";

/// Remove the staging folder that a note names, then the note.
fn forget(note: &Path, log: &Ledger) -> Result<()> {
    // A note cut short was never followed by a restore.
    if let Some(stage) = fs::read_to_string(note)?.strip_suffix('\n').map(Path::new)
        && stage
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with(&format!(".stage-{}-", log.id().simple())))
    {
        super::remove(stage)?;
    }
    fs::remove_file(note)?;
    Ok(())
}

fn stamp(id: &str) -> Option<u64> {
    let digits = id.strip_prefix("set-")?;
    if digits.len() != 20 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

fn now() -> Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| d.as_nanos().try_into().ok())
        .ok_or_else(|| Error::Mismatch("system clock".into()))
}

impl Backups {
    /// Serialize listing, rotation, restore and update across processes.
    pub fn open(
        root: &Path,
        plan: Plan,
        log: Ledger,
        interval_seconds: NonZeroU64,
        keep: NonZeroUsize,
    ) -> Result<Self> {
        let directory = File::open(root)?;
        directory.try_lock().map_err(|_| Error::Busy)?;
        // A killed run cannot remove its unfinished folders, which hold data
        // that may since have been withdrawn. Nobody else works here now. What
        // cannot be removed must not stop a backup or a rollback. It is tried
        // again next time.
        for entry in fs::read_dir(root)? {
            let entry = entry?;
            let name = entry.file_name();
            let unfinished = name.to_str().is_some_and(|name| {
                [".stage-", ".retired-"]
                    .iter()
                    .filter_map(|kind| name.strip_prefix(kind))
                    .any(|id| Uuid::parse_str(id).is_ok())
            });
            if unfinished && entry.file_type()?.is_dir() {
                let _ = fs::remove_dir_all(entry.path());
            }
            if name.to_str().is_some_and(|n| n.starts_with(RESTORING)) {
                let _ = forget(&entry.path(), &log);
            }
        }
        Ok(Self {
            root: root.into(),
            directory,
            plan,
            log,
            interval: interval_seconds,
            keep,
        })
    }

    pub fn list(&self) -> Result<Vec<String>> {
        let mut sets = Vec::new();
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            let name = entry.file_name();
            if let Some(id) = name.to_str().filter(|v| stamp(v).is_some()) {
                if !entry.file_type()?.is_dir() {
                    return Err(Error::Mismatch(id.into()));
                }
                sets.push(id.to_owned());
            }
        }
        sets.sort_unstable();
        Ok(sets)
    }

    fn named(&self, id: &str) -> Plan {
        let mut plan = self.plan.clone();
        plan.set_id = Some(id.to_owned());
        plan
    }

    fn existing(&self, id: &str) -> Result<PathBuf> {
        if stamp(id).is_none()
            || !self
                .root
                .join(id)
                .symlink_metadata()
                .is_ok_and(|m| m.is_dir())
        {
            return Err(Error::Mismatch("backup identifier".into()));
        }
        Ok(self.root.join(id))
    }

    pub async fn verify(&self, id: &str) -> Result<()> {
        self.named(id).verify(&self.existing(id)?, &self.log).await
    }

    pub async fn restore(&self, target: &mut Client, id: &str, dest: &Path) -> Result<Review> {
        let set = self.existing(id)?;
        // The staging folder is outside this one. If the restore is killed and
        // never repeated, only this note can lead to it.
        let dest = std::path::absolute(dest)?;
        let note = self.root.join(format!("{RESTORING}{}", Uuid::new_v4()));
        let stage = super::staging(&dest, self.log.id())?;
        let stage = stage
            .to_str()
            .ok_or_else(|| Error::Mismatch("the destination must be a UTF-8 path".into()))?;
        fs::write(&note, format!("{stage}\n"))?;
        File::open(&note)?.sync_all()?;
        self.directory.sync_all()?;
        let result = self.named(id).restore(target, &set, &dest, &self.log).await;
        let _ = forget(&note, &self.log);
        result
    }

    fn publish(&self, stage: &Path, id: &str) -> Result<()> {
        fs::rename(stage, self.root.join(id))?;
        self.directory.sync_all()?;
        Ok(())
    }

    /// Missing an entire scheduled interval merits a notice on the next run.
    pub fn overdue(&self) -> Result<bool> {
        let time = now()?;
        Ok(self.list()?.last().is_some_and(|id| {
            time.saturating_sub(stamp(id).unwrap()) / 1_000_000_000
                >= self.interval.get().saturating_mul(2)
        }))
    }

    fn next(&self, force: bool) -> Result<Option<String>> {
        let time = now()?;
        if let Some(last) = self.list()?.last() {
            let elapsed = time
                .checked_sub(stamp(last).unwrap())
                .ok_or_else(|| Error::Mismatch("backup time ahead of clock".into()))?;
            if !force && elapsed / 1_000_000_000 < self.interval.get() {
                return Ok(None);
            }
            if elapsed == 0 {
                return Err(Error::Busy);
            }
        }
        Ok(Some(format!("set-{time:020}")))
    }

    /// One scheduler tick. Manual runs bypass the interval, never the checks.
    pub async fn run(
        &mut self,
        source: &mut Client,
        files: &LargeFiles,
        force: bool,
    ) -> Result<Option<String>> {
        let next = self.next(force)?;
        if let Some(id) = &next {
            let scratch = Scratch::new(&self.root)?;
            let stage = scratch.0.join("set");
            let plan = self.named(id);
            plan.capture(source, files, &stage, &self.log).await?;
            plan.verify(&stage, &self.log).await?;
            self.publish(&stage, id)?;
        }
        let sets = self.list()?;
        let excess = sets.len().saturating_sub(self.keep.get());
        // Check the entire rotation before removing even one fallback. Retry a
        // failed prune on the next tick even when no new capture is due.
        if excess > 0 {
            for id in &sets {
                self.verify(id).await?;
            }
            for id in &sets[..excess] {
                let retired = self.root.join(format!(".retired-{}", Uuid::new_v4()));
                fs::rename(self.existing(id)?, &retired)?;
                self.directory.sync_all()?;
                fs::remove_dir_all(retired)?;
            }
        } else if next.is_none()
            && let Some(last) = sets.last()
        {
            self.verify(last).await?;
        }
        Ok(next)
    }

    /// [`Plan::collect`] for the plan of these backups. A set has copies of its own.
    pub async fn collect(&self, source: &mut Client, catalog: &Catalog) -> Result<usize> {
        self.plan.collect(source, catalog).await
    }

    /// Turn a full copy of the installation into an empty one with the same
    /// schema, for a rehearsal and for going back to this version later.
    /// Bindings of local logins stay.
    pub async fn clear(&self, copy: &mut Client) -> Result<()> {
        self.plan.clear(copy).await
    }

    /// Publish the rehearsed set before replacing the executable, even when
    /// its health check subsequently fails. The installer receives its name.
    /// Rotation waits for a normal tick.
    pub async fn upgrade(
        &mut self,
        source: &mut Client,
        trial: &mut Client,
        files: &LargeFiles,
        install: impl FnOnce(&str) -> Result<()>,
    ) -> Result<String> {
        let id = self.next(true)?.ok_or(Error::Busy)?;
        let scratch = Scratch::new(&self.root)?;
        let stage = scratch.0.join("set");
        self.named(&id)
            .upgrade(source, trial, files, &stage, &self.log, async |_| {
                self.publish(&stage, &id)?;
                install(&id)
            })
            .await?;
        Ok(id)
    }
}
