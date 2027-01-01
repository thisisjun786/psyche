// SPDX-License-Identifier: AGPL-3.0-only
//! Local filesystem Forge. The core owns the private directories and authorizes
//! each operation. Only mediated worktrees can publish to the catalog.
pub(super) mod backup;
pub mod github;
mod history;
pub mod landing;
mod large;
#[cfg(unix)]
pub(crate) mod pointer;
#[cfg(unix)]
mod run;
#[cfg(unix)]
pub mod snapshot;
#[cfg(unix)]
pub mod sync;
mod worktree;

use super::{Error, Ledger, Result, Scratch, digest, ledger::Locked};
pub use large::Threshold;
use std::collections::BTreeMap;
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use tokio_postgres::{Client, GenericClient};
use uuid::Uuid;
pub use worktree::Worktree;

#[derive(Clone)]
pub struct Forge {
    root: PathBuf,
    log: Ledger,
    large: Option<large::Large>,
}

/// One explicit outbound publication to a dedicated mirror.
pub enum Mirror<'a> {
    Local(&'a Path),
    GitHub {
        owner: &'a str,
        repository: &'a str,
        action: &'a str,
    },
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

fn output(mut cmd: Command, input: &[u8]) -> Result<Vec<u8>> {
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut stdin = child.stdin.take().unwrap();
    // Git answers before it has read everything. Waiting for either end alone
    // could fill the other pipe and stop both.
    let (sent, out) = std::thread::scope(|scope| {
        let sent = scope.spawn(move || stdin.write_all(input));
        let out = child.wait_with_output();
        (sent.join(), out)
    });
    let out = out?;
    sent.map_err(|_| invalid())??;
    if !out.status.success() {
        return Err(invalid());
    }
    Ok(out.stdout)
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

fn refs(dir: &Path) -> Result<String> {
    if git(dir, &["symbolic-ref", "HEAD"], b"")? != b"refs/heads/main\n" {
        return Err(invalid());
    }
    let refs = git(dir, &["show-ref"], b"")?;
    if !refs.ends_with(b"\n")
        || !refs
            .split(|&b| b == b'\n')
            .any(|line| line.ends_with(b" refs/heads/main"))
    {
        return Err(invalid());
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

    pub fn new(root: PathBuf, log: Ledger) -> Self {
        Self {
            root,
            log,
            large: None,
        }
    }
    pub fn ledger(&self) -> &Ledger {
        &self.log
    }

    async fn guard(&self, db: &Client) -> Result<Locked> {
        let id: Uuid = db
            .query_one("SELECT ledger FROM psyche_seat.recovery", &[])
            .await?
            .try_get(0)?;
        if id != self.log.id() {
            return Err(Error::Ledger);
        }
        self.log.lock()
    }

    pub async fn create(&self, db: &Client, repo: &str) -> Result<()> {
        name(repo)?;
        let _guard = self.guard(db).await?;
        fs::create_dir_all(&self.root)?;
        let generation = Uuid::new_v4();
        let dir = self.root.join(generation.to_string());
        init(&dir)?;
        let tree = git(&dir, &["mktree"], b"")?;
        let head = git(
            &dir,
            &[
                "commit-tree",
                history::oid(&tree)?,
                "-m",
                "Start repository",
            ],
            b"",
        )?;
        git(
            &dir,
            &["update-ref", "refs/heads/main", history::oid(&head)?],
            b"",
        )?;
        durable(&dir)?;
        db.execute(
            "INSERT INTO psyche_forge.repositories VALUES ($1,$2,$3)",
            &[&repo, &generation, &refs(&dir)?],
        )
        .await?;
        Ok(())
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

    /// Export a standalone copy, with the large files themselves in place of
    /// their pointers. The core must authorize releasing the bytes.
    pub async fn clone_into(&self, db: &Client, repo: &str, dest: &Path) -> Result<()> {
        let guard = self.guard(db).await?;
        let tmp = Scratch::new(&self.root)?;
        let View { dir, .. } = self.view(db, repo, &guard, &tmp).await?;
        clone(&dir, dest, "main")?;
        let filled = self.fill(dest).await;
        if filled.is_err() {
            // A copy with pointers left in it would look complete.
            fs::remove_dir_all(dest)?;
        }
        filled
    }

    /// Publish only local branches. A failed push has an uncertain outcome.
    /// Reconcile the remote refs before authorizing another attempt.
    pub async fn sync(&self, db: &Client, repo: &str, mirror: Option<Mirror<'_>>) -> Result<()> {
        let Some(mirror) = mirror else { return Ok(()) };
        let mut guard = self.guard(db).await?;
        if guard.review.is_some() {
            return Err(Error::ReviewRequired);
        }
        let tmp = Scratch::new(&self.root)?;
        let View { dir, .. } = self.view(db, repo, &guard, &tmp).await?;
        let mut local = None;
        let remote = match mirror {
            Mirror::Local(dir) => {
                let dir = dir.canonicalize()?;
                if dir.starts_with(self.root.canonicalize()?)
                    || git(&dir, &["rev-parse", "--is-bare-repository"], b"")? != b"true\n"
                {
                    return Err(invalid());
                }
                let marker = dir.join("psyche-mirror");
                let key = format!("{}:{repo}", self.log.id());
                if marker.try_exists()? {
                    if fs::read_to_string(&marker)? != key {
                        return Err(invalid());
                    }
                } else {
                    if !git(&dir, &["for-each-ref"], b"")?.is_empty()
                        || !git(
                            &dir,
                            &["cat-file", "--batch-all-objects", "--batch-check"],
                            b"",
                        )?
                        .is_empty()
                    {
                        return Err(Error::Occupied);
                    }
                    fs::File::create_new(&marker)?.write_all(key.as_bytes())?;
                }
                local = Some(dir.clone());
                path(&dir)?.to_owned()
            }
            Mirror::GitHub {
                owner,
                repository,
                action,
            } => {
                name(owner)?;
                name(repository)?;
                guard.start(action)?;
                format!("https://github.com/{owner}/{repository}.git")
            }
        };
        git(
            &dir,
            &[
                "push",
                "--atomic",
                "--prune",
                &remote,
                "+refs/heads/*:refs/heads/*",
            ],
            b"",
        )?;
        if let Some(mirror) = local {
            git(&mirror, &["symbolic-ref", "HEAD", "refs/heads/main"], b"")?;
            // Only a dedicated, exclusively owned local mirror can reclaim old
            // objects. A public host controls retention of previous exports.
            if !guard.blocked.is_empty() {
                git(&mirror, &["reflog", "expire", "--expire=now", "--all"], b"")?;
                git(&mirror, &["gc", "--prune=now"], b"")?;
                if !git(&mirror, &["fsck", "--unreachable"], b"")?.is_empty() {
                    return Err(invalid());
                }
            }
        }
        Ok(())
    }

    pub async fn open_issue(&self, db: &Client, repo: &str, card: &str) -> Result<Uuid> {
        let (group, item) = card.split_once('/').ok_or_else(invalid)?;
        name(group)?;
        name(item)?;
        let _guard = self.guard(db).await?;
        let id = Uuid::new_v4();
        db.execute(
            "INSERT INTO psyche_forge.issues(id,repository,card) VALUES ($1,$2,$3)",
            &[&id, &repo, &card],
        )
        .await?;
        Ok(id)
    }

    /// Record the exact comparison, never a second copy of the patch.
    pub async fn review(&self, db: &Client, issue: Uuid, base: &str, head: &str) -> Result<String> {
        let guard = self.guard(db).await?;
        let row = db
            .query_one(
                "SELECT repository FROM psyche_forge.issues WHERE id=$1 AND NOT closed",
                &[&issue],
            )
            .await?;
        let tmp = Scratch::new(&self.root)?;
        let view = self.view(db, row.try_get(0)?, &guard, &tmp).await?;
        let patch = diff(&view.dir, base, head)?;
        // A second withdrawal must start from the exact graph the reviewer
        // saw. Intermediate IDs cannot be derived from a later clean graph.
        if !view.rewritten.is_empty() {
            let next = Uuid::new_v4();
            let dest = self.root.join(next.to_string());
            fs::rename(view.dir, &dest)?;
            publish(db, view.id, next, &dest, view.rewritten).await?;
        }
        db.execute(
            "INSERT INTO psyche_forge.reviews VALUES ($1,$2,$3,$2,$3) ON CONFLICT DO NOTHING",
            &[&issue, &base, &head],
        )
        .await?;
        Ok(patch)
    }

    pub async fn close_issue(&self, db: &Client, issue: Uuid) -> Result<()> {
        let _guard = self.guard(db).await?;
        db.query_one(
            "UPDATE psyche_forge.issues SET closed=true WHERE id=$1 AND NOT closed RETURNING id",
            &[&issue],
        )
        .await?;
        Ok(())
    }
}

fn clone(source: &Path, dest: &Path, branch: &str) -> Result<()> {
    if dest.try_exists()? {
        return Err(Error::Occupied);
    }
    let dest = std::path::absolute(dest)?;
    git(
        source,
        &[
            "clone",
            "--no-local",
            "--branch",
            branch,
            "--",
            ".",
            path(&dest)?,
        ],
        b"",
    )?;
    // Keep the remote-tracking refs, but never grant access to a private generation.
    git(&dest, &["config", "--unset-all", "remote.origin.url"], b"")?;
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
