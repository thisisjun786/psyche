// SPDX-License-Identifier: AGPL-3.0-only
//! The built-in Git server of an installation: repositories, issues, pull
//! requests and research documents. It needs no other host and no network.
//!
//! A repository is a folder that never changes its branches. Each change makes a
//! successor beside it, and PostgreSQL names the folder that counts. So a backup
//! sees issues, branches and files of the same instant, and a program that stops
//! halfway leaves the old state.
#[cfg(unix)]
mod area;
#[cfg(unix)]
mod ask;
pub(crate) mod backup;
#[cfg(unix)]
mod changed_tests;
#[cfg(unix)]
mod files;
#[cfg(unix)]
pub mod folder;
mod history;
#[cfg(unix)]
mod issues;
mod large;
#[cfg(unix)]
mod lfs;
#[cfg(unix)]
pub mod lfs_agent;
#[cfg(unix)]
mod passes;
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) mod pointer;
#[cfg(unix)]
mod pulls;
#[cfg(unix)]
mod serving;
#[cfg(unix)]
pub mod snapshot;
#[cfg(unix)]
mod versions;
mod worktree;

#[cfg(unix)]
pub use area::{Kind, Repository};
#[cfg(unix)]
pub use ask::{Ask, Service};
#[cfg(unix)]
pub use changed_tests::{ChangedTest, TestChange};
#[cfg(unix)]
pub use files::{Change, Entry, Text};
#[cfg(unix)]
pub use issues::{Issue, Remark};
pub use large::Threshold;
#[cfg(unix)]
pub use lfs::Hub;
#[cfg(unix)]
pub use passes::Caller;
#[cfg(unix)]
pub use pulls::{Check, Landed, Pull, Verdict};
#[cfg(unix)]
pub use serving::{Admit, router};
#[cfg(unix)]
pub use versions::Version;

use crate::recovery::{Error, Ledger, Result, Scratch, digest, ledger::Locked};
use std::collections::BTreeMap;
use std::{
    cell::RefCell,
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};
use tokio_postgres::{Client, GenericClient};
use uuid::Uuid;
pub use worktree::Worktree;

#[derive(Clone)]
pub struct Forge {
    root: PathBuf,
    log: Option<Ledger>,
    large: Option<large::Large>,
}

#[derive(Debug, thiserror::Error)]
pub enum ForgeError {
    #[error("{0}")]
    Invalid(String),
    #[error("there is no {0}")]
    Missing(String),
    /// The state is not the one the caller saw or needs. Nothing changed.
    #[error("{0}")]
    Conflict(String),
    #[error("this pass does not allow {0}")]
    Forbidden(&'static str),
    #[error(transparent)]
    Store(#[from] Error),
}

impl From<tokio_postgres::Error> for ForgeError {
    fn from(error: tokio_postgres::Error) -> Self {
        Self::Store(error.into())
    }
}

impl From<std::io::Error> for ForgeError {
    fn from(error: std::io::Error) -> Self {
        Self::Store(error.into())
    }
}

const MAX_DEPTH: usize = 128;

fn invalid() -> Error {
    Error::Mismatch("local Git repository".into())
}

fn path(dir: &Path) -> Result<&str> {
    dir.to_str().ok_or_else(invalid)
}

fn name(value: &str) -> Result<()> {
    if value.len() > 128
        || !value.starts_with(|c: char| c.is_ascii_alphanumeric())
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        || value.contains("..")
        || value.ends_with('.')
        || value.ends_with(".lock")
    {
        return Err(invalid());
    }
    Ok(())
}

/// Git without the settings, hooks and prompts of this computer.
fn command(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    for (key, _) in std::env::vars_os() {
        if key.as_encoded_bytes().starts_with(b"GIT_") && key != "GIT_ASKPASS" {
            cmd.env_remove(key);
        }
    }
    cmd.current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ALLOW_PROTOCOL", "file:https")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "user.name=Psyche Forge",
            "-c",
            "user.email=forge@localhost",
            "-c",
            "gc.auto=0",
            "-c",
            "core.fsync=all",
            "-c",
            "core.attributesFile=/dev/null",
            "-c",
            "core.excludesFile=/dev/null",
        ]);
    cmd
}

fn git(dir: &Path, args: &[&str], input: &[u8]) -> Result<Vec<u8>> {
    let mut cmd = command(dir);
    cmd.args(args);
    output(cmd, input)
}

/// Lets a caller that gives up end the Git it waits for, and what would follow.
#[derive(Clone, Default)]
struct Halt(Arc<Mutex<(bool, Option<Child>)>>);

thread_local! {
    static HALT: RefCell<Halt> = RefCell::default();
}

impl Halt {
    fn held(&self) -> MutexGuard<'_, (bool, Option<Child>)> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn stop(&self) {
        let mut held = self.held();
        held.0 = true;
        if let Some(child) = &mut held.1 {
            // It can have ended by itself.
            let _ = child.kill();
        }
    }

    /// Every Git that `work` runs on this thread ends with a stop.
    fn over<T>(self, work: impl FnOnce() -> T) -> T {
        struct Before(Halt);
        impl Drop for Before {
            fn drop(&mut self) {
                HALT.set(std::mem::take(&mut self.0));
            }
        }
        let _before = Before(HALT.replace(self));
        work()
    }
}

fn output(mut cmd: Command, input: &[u8]) -> Result<Vec<u8>> {
    let halt = HALT.with_borrow(Clone::clone);
    let mut held = halt.held();
    if held.0 {
        return Err(invalid());
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    held.1 = Some(child);
    drop(held);
    // Git answers before it has read everything. Waiting for either end alone
    // could fill the other pipe and stop both.
    let (sent, out) = std::thread::scope(|scope| {
        let sent = scope.spawn(move || stdin.write_all(input));
        let mut out = Vec::new();
        let read = stdout.read_to_end(&mut out);
        (sent.join(), read.map(|_| out))
    });
    let child = halt.held().1.take();
    let ended = child.ok_or_else(invalid)?.wait()?;
    let out = out?;
    sent.map_err(|_| invalid())??;
    if !ended.success() {
        return Err(invalid());
    }
    Ok(out)
}

fn init(dir: &Path) -> Result<()> {
    fs::create_dir(dir)?;
    git(
        dir,
        &[
            "init",
            "--bare",
            "--initial-branch=main",
            "--object-format=sha1",
            "--template=",
        ],
        b"",
    )?;
    Ok(())
}

/// A repository with one commit and no files.
fn start(dir: &Path) -> Result<()> {
    init(dir)?;
    let tree = git(dir, &["mktree"], b"")?;
    let tree = history::oid(&tree)?;
    let head = git(dir, &["commit-tree", tree, "-m", "Start repository"], b"")?;
    let head = history::oid(&head)?;
    git(dir, &["update-ref", "refs/heads/main", head], b"")?;
    Ok(())
}

/// What the branches and tags of a repository are. Its trunk must be there.
fn refs(dir: &Path) -> Result<String> {
    let trunk = git(dir, &["symbolic-ref", "HEAD"], b"")?;
    let mut refs = git(dir, &["show-ref"], b"")?;
    let ending = [b" ", trunk.as_slice()].concat();
    if !trunk.starts_with(b"refs/heads/")
        || !refs
            .split_inclusive(|&b| b == b'\n')
            .any(|line| line.ends_with(&ending))
    {
        return Err(invalid());
    }
    if trunk != b"refs/heads/main\n" {
        refs.extend(trunk);
    }
    Ok(digest(&refs).to_string())
}

// Git fsyncs objects and refs. Flush their directory entries before PostgreSQL
// can publish the new generation, including directories created by a rename.
fn durable(dir: &Path) -> Result<()> {
    fn sync_tree(dir: &Path) -> Result<()> {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                sync_tree(&entry.path())?;
            }
        }
        fs::File::open(dir)?.sync_all()?;
        Ok(())
    }
    sync_tree(dir)?;
    fs::File::open(dir.join(".."))?.sync_all()?;
    fs::File::open(dir.join("../.."))?.sync_all()?;
    Ok(())
}

/// Make the tables that an older installation does not have yet.
pub(crate) async fn install(tx: &tokio_postgres::Transaction<'_>) -> Result<()> {
    tx.batch_execute(include_str!("schema.sql")).await?;
    Ok(())
}

struct View {
    id: Uuid,
    dir: PathBuf,
    rewritten: BTreeMap<String, String>,
}

async fn publish(
    db: &impl GenericClient,
    old: Uuid,
    next: Uuid,
    dir: &Path,
    rewritten: BTreeMap<String, String>,
) -> Result<()> {
    durable(dir)?;
    let (before, after): (Vec<_>, Vec<_>) = rewritten.into_iter().unzip();
    db.query_one(
        include_str!("publish.sql"),
        &[&old, &next, &refs(dir)?, &before, &after],
    )
    .await?;
    Ok(())
}

impl Forge {
    /// Run with the owner connection on both source and fresh restore targets.
    pub async fn prepare(db: &Client) -> Result<()> {
        db.batch_execute(include_str!("schema.sql")).await?;
        Ok(())
    }

    /// Without the ledger of its backups, an installation keeps everything that
    /// is pushed. Copies of withdrawn words need [`Self::new`].
    pub fn open(root: PathBuf, log: Option<Ledger>) -> Self {
        Self {
            root,
            log,
            large: None,
        }
    }

    pub fn new(root: PathBuf, log: Ledger) -> Self {
        Self::open(root, Some(log))
    }

    fn log(&self) -> Result<&Ledger> {
        self.log.as_ref().ok_or(Error::Ledger)
    }

    async fn guard(&self, db: &Client) -> Result<Locked> {
        let id: Uuid = db
            .query_one("SELECT ledger FROM psyche_seat.recovery", &[])
            .await?
            .try_get(0)?;
        let log = self.log()?;
        if id != log.id() {
            return Err(Error::Ledger);
        }
        log.lock()
    }

    // Resolve a generation under the withdrawal lock. Never expose the private
    // source repository or copy its unreachable objects to the caller.
    async fn view(&self, db: &Client, repo: &str, guard: &Locked, tmp: &Scratch) -> Result<View> {
        let row = db
            .query_one(
                "SELECT generation,refs FROM psyche_forge.repositories WHERE name=$1",
                &[&repo],
            )
            .await?;
        let id: Uuid = row.try_get(0)?;
        let dir = self.root.join(id.to_string());
        if refs(&dir)? != row.try_get::<_, String>(1)? {
            return Err(invalid());
        }
        if guard.blocked.is_empty() {
            return Ok(View {
                id,
                dir,
                rewritten: BTreeMap::new(),
            });
        }
        let clean = tmp.0.join("clean");
        let rewritten = history::clean(&dir, &clean, &guard.blocked)?;
        Ok(View {
            id,
            dir: clean,
            rewritten,
        })
    }

    /// Export a standalone copy, on `branch` or the trunk, with the large files
    /// themselves in place of their pointers. Those of Git LFS stay pointers until
    /// its client runs, see [`lfs_agent`]. The core must authorize releasing
    /// the bytes.
    #[cfg(unix)]
    pub async fn clone_into(
        &self,
        db: &mut Client,
        repo: &str,
        branch: Option<&str>,
        dest: &Path,
    ) -> std::result::Result<(), ForgeError> {
        let area = self.area(db, repo).await?;
        let branch = branch.unwrap_or(&area.about.trunk).to_owned();
        if area::tip(&area.dir, &branch).is_none() {
            return Err(ForgeError::Missing(format!("branch {branch}")));
        }
        let copy = dest.to_owned();
        area::aside(move || Ok(clone(&area.dir, &copy, &branch)?)).await?;
        let filled = self.fill(dest).await;
        if filled.is_err() {
            // A copy with pointers left in it would look complete.
            fs::remove_dir_all(dest)?;
        }
        Ok(filled?)
    }
}

fn clone(source: &Path, dest: &Path, branch: &str) -> Result<()> {
    if dest.try_exists()? {
        return Err(Error::Occupied);
    }
    let dest = std::path::absolute(dest)?;
    let made = copy(source, &dest, branch);
    if made.is_err() {
        // Half a copy would be in the way of the next try.
        let _ = fs::remove_dir_all(&dest);
    }
    made
}

fn copy(source: &Path, dest: &Path, branch: &str) -> Result<()> {
    git(
        source,
        &[
            "clone",
            "--no-local",
            "--branch",
            branch,
            "--",
            ".",
            path(dest)?,
        ],
        b"",
    )?;
    // Keep the remote-tracking refs, but never grant access to a private generation.
    git(dest, &["config", "--unset-all", "remote.origin.url"], b"")?;
    Ok(())
}

fn diff(dir: &Path, base: &str, head: &str) -> Result<String> {
    for id in [base, head] {
        if history::oid(id.as_bytes())? != id
            || git(dir, &["cat-file", "-t", id], b"")? != b"commit\n"
        {
            return Err(invalid());
        }
    }
    String::from_utf8(git(dir, &["diff", "--no-ext-diff", base, head, "--"], b"")?)
        .map_err(|_| invalid())
}
