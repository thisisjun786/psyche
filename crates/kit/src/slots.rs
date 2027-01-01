// SPDX-License-Identifier: AGPL-3.0-only
//! A place of its own for each job on a worker, removed when the job is over.
//!
//! ```text
//! <root>/active/<slot>/work   the job's folder
//!                     /tmp    its temporary files
//!                     /out    results to keep: logs, builds, unsent reports
//! <root>/kept/<slot>/         what a finished job left behind on purpose
//! ```
//!
//! [`Slot::finish`] ends what the job started and removes its place. It never
//! removes work that exists nowhere else: whatever lies in `out`, a slot the
//! job marked with [`Slot::retain`], and Git changes that were not committed
//! or sent. Those move to `kept` with a reason until [`Slots::discard`].
//! Nothing outside the root is ever removed, and links are not followed.
//! [`Slots::throwaway`] is for copies of something that is safe elsewhere. It
//! keeps nothing.
use psys_tools::outbound::Outbound;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::fs::{self, File};
use std::io;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

mod processes;
mod unsent;

/// Marks every process of a slot, so that a later start can find them.
const MARKER: &str = "PSYCHE_SLOT";
const RECORD: &str = "slot.json";

#[derive(Debug)]
pub enum SlotError {
    /// Every slot is in use. Give the job to another worker or let it wait.
    Full,
    /// The job already has a slot here.
    Taken,
    /// Another process uses this folder for its slots.
    InUse,
    /// Processes of the job would not end. Its files stay as they are.
    StillRunning(Vec<u32>),
    Io(io::Error),
}

impl fmt::Display for SlotError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Full => f.write_str("every slot is in use"),
            Self::Taken => f.write_str("this job already has a slot"),
            Self::InUse => f.write_str("another process uses this slot folder"),
            Self::StillRunning(pids) => write!(f, "processes of the job still run: {pids:?}"),
            Self::Io(error) => write!(f, "the slot folder: {error}"),
        }
    }
}

impl std::error::Error for SlotError {}

impl From<io::Error> for SlotError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Why something stayed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Keep {
    /// Only the `out` folder stayed.
    Results,
    /// The job asked for it.
    Asked(String),
    /// Git changes that exist only here, or a repository Git could not read.
    Unsent(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Finished {
    Removed,
    Kept { path: PathBuf, why: Keep },
}

/// What became of a slot that an earlier process left.
#[derive(Debug)]
pub struct Reclaimed {
    /// Empty if the record of the slot was never written.
    pub job: String,
    pub result: Result<Finished, SlotError>,
}

/// Something a finished job left.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeptSlot {
    pub id: String,
    pub job: String,
    pub why: Keep,
    pub path: PathBuf,
}

#[derive(Serialize, Deserialize)]
struct Record {
    job: String,
    #[serde(default)]
    keep: Option<Keep>,
}

struct Inner {
    root: PathBuf,
    max: u32,
    /// Everything here is a copy, so nothing of it is kept.
    throwaway: bool,
    /// Slot by job.
    live: Mutex<BTreeMap<String, String>>,
    /// Held as long as anything here can change the folder.
    lock: File,
}

impl Drop for Inner {
    /// Closing the file is not enough. A program that another thread starts at
    /// this moment holds a copy of it until it runs.
    fn drop(&mut self) {
        let _ = self.lock.unlock();
    }
}

/// The slots of one worker. Clones share them.
#[derive(Clone)]
pub struct Slots(Arc<Inner>);

impl Slots {
    /// Take over `root`, a folder for slots alone, and clear what an earlier
    /// process left there. Its programs are ended first.
    ///
    /// # Errors
    /// Fails if the folder cannot be used or another process uses it. A slot
    /// that could not be cleared is reported in the list instead. It stays, and
    /// [`Self::reclaim`] tries again.
    pub fn open(root: &Path, max: u32) -> Result<(Self, Vec<Reclaimed>), SlotError> {
        Self::take(root, max, false)
    }

    /// The same for disposable copies. A finished slot goes with all it holds.
    ///
    /// # Errors
    /// As for [`Self::open`].
    pub fn throwaway(root: &Path, max: u32) -> Result<(Self, Vec<Reclaimed>), SlotError> {
        Self::take(root, max, true)
    }

    fn take(root: &Path, max: u32, throwaway: bool) -> Result<(Self, Vec<Reclaimed>), SlotError> {
        private(root)?;
        let root = root.canonicalize()?;
        for name in ["active", "kept", "trash"] {
            private(&root.join(name))?;
        }
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(root.join("lock"))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(fs::TryLockError::WouldBlock) => return Err(SlotError::InUse),
            Err(fs::TryLockError::Error(error)) => return Err(error.into()),
        }
        let slots = Self(Arc::new(Inner {
            root,
            max,
            throwaway,
            live: Mutex::default(),
            lock,
        }));
        let left = slots.reclaim()?;
        Ok((slots, left))
    }

    fn live(&self) -> MutexGuard<'_, BTreeMap<String, String>> {
        self.0.live.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[must_use]
    pub fn max(&self) -> u32 {
        self.0.max
    }

    /// Slots in use, for [`node::pressure`](crate::node::pressure).
    #[must_use]
    pub fn active(&self) -> u32 {
        u32::try_from(self.live().len()).unwrap_or(u32::MAX)
    }

    /// Give a job its place.
    ///
    /// # Errors
    /// Fails if every slot is in use, the job has one already or the folders
    /// cannot be made. Nothing is left behind then.
    pub fn acquire(&self, job: &str) -> Result<Slot, SlotError> {
        let id = id()?;
        {
            let mut live = self.live();
            if live.contains_key(job) {
                return Err(SlotError::Taken);
            }
            if live.len() >= self.0.max as usize {
                return Err(SlotError::Full);
            }
            live.insert(job.into(), id.clone());
        }
        let slot = Slot {
            path: self.0.root.join("active").join(&id),
            slots: self.clone(),
            id,
            job: job.into(),
            open: true,
        };
        let made = private(&slot.path)
            .and_then(|()| slot.record(None))
            .and_then(|()| {
                [slot.work(), slot.tmp(), slot.out()]
                    .iter()
                    .try_for_each(|folder| private(folder))
            });
        match made {
            Ok(()) => Ok(slot),
            // Dropping the empty slot removes it and frees its place.
            Err(error) => Err(error.into()),
        }
    }

    /// Clear every slot that no job of this process holds. [`Self::open`]
    /// already did it once.
    ///
    /// # Errors
    /// Fails if the folder cannot be read.
    pub fn reclaim(&self) -> Result<Vec<Reclaimed>, SlotError> {
        // A removal that was cut short had already been decided.
        for entry in fs::read_dir(self.0.root.join("trash"))? {
            let entry = entry?;
            if ours(&entry)?.is_some() {
                remove(&entry.path())?;
            }
        }
        let mut left = Vec::new();
        for entry in fs::read_dir(self.0.root.join("active"))? {
            let entry = entry?;
            // Whatever has another name or is a link was not made here.
            let Some(id) = ours(&entry)? else {
                continue;
            };
            if self.live().values().any(|live| *live == id) {
                continue;
            }
            let record = read(&entry.path());
            let job = record.as_ref().map_or("", |r| &r.job).to_owned();
            // Without a record the slot was never handed out.
            let keep = record.and_then(|record| record.keep);
            left.push(Reclaimed {
                result: self.clear(&id, keep, None),
                job,
            });
        }
        Ok(left)
    }

    /// Everything finished jobs left, oldest name first.
    ///
    /// # Errors
    /// Fails if the folder cannot be read.
    pub fn kept(&self) -> Result<Vec<KeptSlot>, SlotError> {
        let mut kept = Vec::new();
        for entry in fs::read_dir(self.0.root.join("kept"))? {
            let entry = entry?;
            let Some(id) = ours(&entry)? else {
                continue;
            };
            let path = entry.path();
            let (job, keep) = read(&path).map_or_else(Default::default, |r| (r.job, r.keep));
            let why = keep.unwrap_or(Keep::Results);
            kept.push(KeptSlot { id, job, why, path });
        }
        kept.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(kept)
    }

    /// Remove what a finished job left, once it is stored elsewhere or no
    /// longer wanted. Returns whether it was there.
    ///
    /// # Errors
    /// Fails if it cannot be removed.
    pub fn discard(&self, kept: &KeptSlot) -> Result<bool, SlotError> {
        if !named(&kept.id) {
            return Ok(false);
        }
        match fs::symlink_metadata(self.0.root.join("kept").join(&kept.id)) {
            Ok(found) if found.is_dir() => {
                self.throw("kept", &kept.id)?;
                Ok(true)
            }
            Ok(_) => Ok(false),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    fn clear(
        &self,
        id: &str,
        asked: Option<Keep>,
        sent: Option<&Path>,
    ) -> Result<Finished, SlotError> {
        let path = self.0.root.join("active").join(id);
        processes::end(&format!("{MARKER}={id}"), &path).map_err(|left| match left {
            processes::Left::Running(pids) => SlotError::StillRunning(pids),
            processes::Left::Unknown(error) => SlotError::Io(error),
        })?;
        if self.0.throwaway {
            self.throw("active", id)?;
            return Ok(Finished::Removed);
        }
        let why = asked.or_else(|| unsent::find(&path.join("work"), sent).map(Keep::Unsent));
        let results = !empty(&path.join("out"))?;
        let Some(why) = why.or(results.then_some(Keep::Results)) else {
            self.throw("active", id)?;
            return Ok(Finished::Removed);
        };
        let job = read(&path).map(|record| record.job).unwrap_or_default();
        // Write the reason first. A crash after this keeps the slot again.
        write(&path, &job, Some(&why))?;
        let _ = remove(&path.join("tmp"));
        if why == Keep::Results {
            remove(&path.join("work"))?;
        }
        let kept = self.0.root.join("kept").join(id);
        fs::rename(&path, &kept)?;
        Ok(Finished::Kept { path: kept, why })
    }

    /// Rename first, so that a crash never leaves half a slot under its name.
    fn throw(&self, from: &str, id: &str) -> io::Result<()> {
        let trash = self.0.root.join("trash").join(id);
        fs::rename(self.0.root.join(from).join(id), &trash)?;
        remove(&trash)
    }
}

/// The place of one job. Dropping it is like [`Self::finish`] without an
/// answer, so a job that panics leaves nothing running either.
pub struct Slot {
    slots: Slots,
    id: String,
    job: String,
    path: PathBuf,
    open: bool,
}

impl Slot {
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }
    #[must_use]
    pub fn job(&self) -> &str {
        &self.job
    }
    /// The job's folder. Clone or unpack its code here.
    #[must_use]
    pub fn work(&self) -> PathBuf {
        self.path.join("work")
    }
    #[must_use]
    pub fn tmp(&self) -> PathBuf {
        self.path.join("tmp")
    }
    /// Whatever is in here outlives the job.
    #[must_use]
    pub fn out(&self) -> PathBuf {
        self.path.join("out")
    }

    /// The variables that keep a program in this slot. A program started
    /// without them is not ended with the job.
    #[must_use]
    pub fn environment(&self) -> Vec<(String, OsString)> {
        let mut variables = vec![(MARKER.into(), self.id.clone().into())];
        variables.extend(["TMPDIR", "TMP", "TEMP"].map(|name| (name.into(), self.tmp().into())));
        variables
    }

    /// A command that runs in the job's folder with its network policy.
    #[must_use]
    pub fn command(&self, program: &str, outbound: &Outbound) -> Command {
        let mut command = outbound.command(program);
        command.current_dir(self.work()).envs(self.environment());
        outbound.environment(&mut command);
        command
    }

    /// Keep the whole slot when the job is over, also after a crash.
    ///
    /// # Errors
    /// Fails if the mark cannot be saved.
    pub fn retain(&self, why: &str) -> Result<(), SlotError> {
        Ok(self.record(Some(&Keep::Asked(why.into())))?)
    }

    fn record(&self, keep: Option<&Keep>) -> io::Result<()> {
        write(&self.path, &self.job, keep)
    }

    /// End the job's programs and remove its place. Work that exists nowhere
    /// else is kept.
    ///
    /// # Errors
    /// Fails if a program would not end or the files cannot be removed. The
    /// slot is then free for another job, its files stay and
    /// [`Slots::reclaim`] tries again.
    pub fn finish(mut self) -> Result<Finished, SlotError> {
        self.close(None)
    }

    /// Like [`Self::finish`], for a job whose code is safe elsewhere, such as
    /// in a stored parcel. `code` is the checkout that was sent. Its commit and
    /// its uncommitted files no longer count. Whatever did not travel still
    /// does: a stash, other branches, other repositories and `out`.
    ///
    /// # Errors
    /// As for [`Self::finish`].
    pub fn finish_sent(mut self, code: &Path) -> Result<Finished, SlotError> {
        self.close(Some(code))
    }

    fn close(&mut self, sent: Option<&Path>) -> Result<Finished, SlotError> {
        self.open = false;
        let keep = read(&self.path).and_then(|record| record.keep);
        let result = self.slots.clear(&self.id, keep, sent);
        self.slots.live().remove(&self.job);
        result
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        if self.open {
            let _ = self.close(None);
        }
    }
}

fn id() -> io::Result<String> {
    use io::Read;
    let mut random = [0; 16];
    File::open("/dev/urandom")?.read_exact(&mut random)?;
    Ok(base16ct::lower::encode_string(&random))
}

fn named(name: &str) -> bool {
    name.len() == 32 && name.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The ID of a slot folder. A link or a foreign name has none.
fn ours(entry: &fs::DirEntry) -> io::Result<Option<String>> {
    let name = entry.file_name().into_string().ok();
    let folder = entry.file_type()?.is_dir();
    Ok(name.filter(|name| folder && named(name)))
}

fn private(folder: &Path) -> io::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(folder)
}

fn read(slot: &Path) -> Option<Record> {
    serde_json::from_slice(&fs::read(slot.join(RECORD)).ok()?).ok()
}

fn write(slot: &Path, job: &str, keep: Option<&Keep>) -> io::Result<()> {
    let record = Record {
        job: job.into(),
        keep: keep.cloned(),
    };
    let staged = slot.join("slot.new");
    let mut file = File::create(&staged)?;
    serde_json::to_writer(&mut file, &record)?;
    file.sync_all()?;
    fs::rename(staged, slot.join(RECORD))
}

fn empty(folder: &Path) -> io::Result<bool> {
    match fs::read_dir(folder) {
        Ok(mut entries) => Ok(entries.next().is_none()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error),
    }
}

/// Remove a folder without following links.
fn remove(folder: &Path) -> io::Result<()> {
    match fs::remove_dir_all(folder) {
        // Module caches are written without permission to change them.
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            unlock(folder)?;
            fs::remove_dir_all(folder)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn unlock(folder: &Path) -> io::Result<()> {
    if !fs::symlink_metadata(folder)?.is_dir() {
        return Ok(());
    }
    fs::set_permissions(folder, fs::Permissions::from_mode(0o700))?;
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            unlock(&entry.path())?;
        }
    }
    Ok(())
}
