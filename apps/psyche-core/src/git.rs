// SPDX-License-Identifier: AGPL-3.0-only
//! The Git server of this installation, for a person, an agent and the jobs of a
//! fleet. Nothing starts it before somebody uses it, and it needs no other host.
pub(crate) mod agent;
mod command;
pub(crate) mod learned;
mod outside;

use crate::{
    cli::Exit,
    config,
    database::{self, Database},
    files,
    program::Failure,
};
pub use command::{HELP, execute};
use psys_git_sync::checkout::ELSEWHERE;
use psys_storage::{
    forge::{Caller, Forge, ForgeError, Service, Threshold, folder, lfs_agent},
    large_files::catalog::Catalog,
    recovery::Ledger,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Output, Stdio},
    sync::Arc,
};
use tokio_postgres::{Client, Config};

/// In the configuration of a working folder: the repository it was cloned from.
const ORIGIN: &str = "psyche.repository";
/// Beside it: where its large files are.
const FILES: &str = "psyche.files";

fn failed(error: impl std::fmt::Display) -> Failure {
    Failure::new(Exit::Failed, error.to_string())
}

pub(crate) fn home() -> Result<PathBuf, Failure> {
    let home = config::home().map_err(|cause| Failure::new(Exit::Config, cause))?;
    Ok(std::path::absolute(home)?)
}

/// What the Git server has to know of the backup settings.
#[derive(Deserialize)]
pub(crate) struct Recovery {
    pub data: PathBuf,
    ledger: PathBuf,
    state: PathBuf,
}

pub(crate) fn recovery() -> Result<Option<Recovery>, Failure> {
    let Some(path) = env::var_os("PSYCHE_RECOVERY").filter(|path| !path.is_empty()) else {
        return Ok(None);
    };
    let wrong = || Failure::new(Exit::Config, "PSYCHE_RECOVERY cannot be read");
    let text = fs::read(path).map_err(|_| wrong())?;
    serde_json::from_slice(&text).map(Some).map_err(|_| wrong())
}

/// The folder of the repositories below the live data that is backed up. What
/// was made before there were backups moves there, and a link stays behind for
/// programs that start without the backup settings.
///
/// # Errors
/// Fails if the repositories are on another disk than the live data.
pub fn backed_up(data: &Path) -> Result<PathBuf, Failure> {
    let root = data.join("git");
    let Ok(before) = home().map(|home| home.join("git")) else {
        return Ok(root);
    };
    if root == before {
        return Ok(root);
    }
    let link = before.is_symlink();
    if !link && before.try_exists()? && !root.try_exists()? {
        fs::create_dir_all(data)?;
        fs::rename(&before, &root).map_err(|error| {
            let (from, to) = (before.display(), root.display());
            failed(format!("move {from} to {to} yourself: {error}"))
        })?;
    }
    #[cfg(unix)]
    if root.is_dir() {
        let to = std::path::absolute(&root)?;
        let stale = || match fs::read_link(&before)? == to {
            true => Ok(()),
            false => fs::remove_file(&before),
        };
        match link.then(stale) {
            // Another command has just replaced it.
            Some(Err(error)) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(error.into());
            }
            _ => {}
        }
        if !before.is_symlink() && !before.try_exists()? {
            // The repositories are found without it while the settings name them.
            let _ = std::os::unix::fs::symlink(to, &before);
        }
    }
    Ok(root)
}

/// Whether this installation has repositories. It makes none.
pub(crate) fn in_use() -> bool {
    let there = |folder: PathBuf| folder.join("git").is_dir();
    home().is_ok_and(there) || recovery().is_ok_and(|set| set.is_some_and(|set| there(set.data)))
}

/// The database that the settings name, or the managed one.
pub(crate) async fn database() -> Result<(Database, Config), Failure> {
    let invalid = |_| Failure::new(Exit::Config, database::INVALID);
    let setting = match env::var_os(database::SETTING) {
        Some(text) => text.into_string().map_err(invalid)?,
        None => database::MANAGED.into(),
    };
    let database = Database::open(&setting).await?;
    let config = Database::config(database.address())?;
    Ok((database, config))
}

/// The repositories, with the hold that keeps their database running.
pub(crate) struct Server {
    pub service: Service,
    catalog: Arc<Catalog>,
    config: Config,
    _database: Database,
}

impl Server {
    pub async fn open() -> Result<Self, Failure> {
        let forge = match recovery()? {
            None => Forge::open(home()?.join("git"), None),
            Some(set) => {
                let checkpoint = set.state.join("checkpoint");
                // Before `psyche backup init` there is no record of withdrawals.
                let log = match checkpoint.try_exists()? {
                    true => Some(Ledger::open_tracked(&set.ledger, &checkpoint).map_err(failed)?),
                    false => None,
                };
                Forge::open(backed_up(&set.data)?, log)
            }
        };
        let (database, config) = database().await?;
        let catalog = files::catalog(&config).await?;
        let forge = forge.with_large_files(catalog.clone(), Threshold::default());
        Ok(Self {
            service: Service::open(forge, config.clone()).await.map_err(failed)?,
            catalog,
            config,
            _database: database,
        })
    }

    /// Remove large files that nobody holds any more, while this serves.
    pub fn tidy(&self) {
        let (config, catalog) = (self.config.clone(), self.catalog.clone());
        tokio::spawn(async move { files::tidy(&config, &catalog).await });
    }

    /// Make a copy with the large files themselves, where new ones become
    /// pointers as soon as Git takes them.
    async fn copy(
        &self,
        db: &mut Client,
        repo: &str,
        branch: Option<&str>,
        folder: &Path,
    ) -> Result<(), ForgeError> {
        let forge = &self.service.forge;
        forge.clone_into(db, repo, branch, folder).await?;
        large(folder).await?;
        // Git saw the pointers. It forgets what it saw and looks again, and finds
        // that the files stand for them. What is to be committed stays the commit,
        // also where another filter would make something else of a file.
        git(folder, &["read-tree", "HEAD"]).await?;
        let _ = run(folder, &["update-index", "-q", "--refresh"]).await;
        let lfs = ["config", "--get-regexp", r"^filter\.lfs\.(clean|process)$"];
        if git(folder, &lfs).await.is_ok() {
            // For a person without Git LFS its pointers stay. So do those of
            // files that the repository came without.
            let _ = run(folder, &["lfs", "pull"]).await;
        }
        Ok(())
    }

    /// Make a working folder, or bring the `origin` branches of one that was made
    /// this way up to date. Its own branches and files stay as they are then.
    pub async fn clone(
        &self,
        repo: &str,
        branch: Option<&str>,
        folder: &Path,
    ) -> Result<Value, ForgeError> {
        let mut db = self.service.connect().await?;
        if !folder.try_exists()? {
            if let Some(parent) = folder.parent() {
                fs::create_dir_all(parent)?;
            }
            self.copy(&mut db, repo, branch, folder).await?;
            git(folder, &["config", ORIGIN, repo]).await?;
        } else if origin(folder).await.as_deref() == Some(repo) {
            let source = self.service.forge.folder(&mut db, repo).await?;
            let source = std::path::absolute(source)?;
            let args = ["fetch", "--quiet", "--prune", "--no-write-fetch-head", "--"];
            let heads = "+refs/heads/*:refs/remotes/origin/*";
            let source = source.to_string_lossy();
            git(folder, &[&args[..], &[&source, heads]].concat()).await?;
            large(folder).await?;
        } else {
            let why = format!("{} is there and is no clone of {repo}", folder.display());
            return Err(ForgeError::Conflict(why));
        }
        let commit = git(folder, &["rev-parse", "HEAD"]).await?;
        Ok(json!({ "folder": folder, "commit": commit }))
    }

    /// Send the commits of a working folder to one branch, forward only.
    pub async fn push(
        &self,
        caller: &Caller,
        folder: &Path,
        repo: Option<String>,
        branch: Option<String>,
    ) -> Result<Value, ForgeError> {
        let repo = match repo {
            Some(repo) => repo,
            None => origin(folder).await.ok_or_else(|| {
                let why = format!("name the repository that {} belongs to", folder.display());
                ForgeError::Invalid(why)
            })?,
        };
        let branch = match branch {
            Some(branch) => branch,
            None => git(folder, &["symbolic-ref", "--short", "HEAD"])
                .await
                .map_err(|_| ForgeError::Invalid("name the branch to push to".into()))?,
        };
        let commit = git(folder, &["rev-parse", "HEAD"]).await?;
        let mut db = self.service.connect().await?;
        let forge = &self.service.forge;
        forge
            .take(&mut db, caller, &repo, &branch, folder, &commit)
            .await?;
        if origin(folder).await.as_deref() == Some(&repo) {
            let seen = format!("refs/remotes/origin/{branch}");
            git(folder, &["update-ref", &seen, &commit]).await?;
        }
        Ok(json!({ "repo": repo, "branch": branch, "commit": commit }))
    }
}

/// Let Git in this folder keep large files out of the history.
async fn large(folder: &Path) -> Result<(), ForgeError> {
    let invalid = |Failure(_, why)| ForgeError::Invalid(why);
    let data = files::folder().map_err(invalid)?;
    let data = std::path::absolute(data)?;
    git(folder, &["config", FILES, &data.to_string_lossy()]).await?;
    folder::prepare(folder, &filter()?)?;
    let program = env::current_exe()?;
    Ok(lfs_agent::prepare(
        folder,
        &program.to_string_lossy(),
        "git lfs-agent",
    )?)
}

/// The command of this program that Git runs as its filter.
pub(crate) fn filter() -> std::io::Result<String> {
    let program = env::current_exe()?;
    let program = program.to_string_lossy().replace('\'', r"'\''");
    Ok(format!("'{program}' git filter"))
}

async fn origin(folder: &Path) -> Option<String> {
    git(folder, &["config", "--local", ORIGIN]).await.ok()
}

/// The person's own Git, in a folder of theirs, and no other one: a hook that runs
/// this program names its repository in the environment.
async fn run(folder: &Path, args: &[&str]) -> std::io::Result<Output> {
    let mut command = tokio::process::Command::new("git");
    for name in ELSEWHERE {
        command.env_remove(name);
    }
    command
        .current_dir(folder)
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(["-c", "core.hooksPath=/dev/null"])
        .args(args)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
}

async fn git(folder: &Path, args: &[&str]) -> Result<String, ForgeError> {
    let out = run(folder, args).await?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr);
        let why = format!("git {}: {}", args[0], why.trim());
        return Err(ForgeError::Invalid(why));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}
