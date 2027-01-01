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
    program::Failure,
};
pub use command::{HELP, execute};
use psys_storage::{
    forge::{Caller, Forge, ForgeError, Service},
    recovery::Ledger,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Output, Stdio},
};

/// In the configuration of a working folder: the repository it was cloned from.
const ORIGIN: &str = "psyche.repository";

fn failed(error: impl std::fmt::Display) -> Failure {
    Failure::new(Exit::Failed, error.to_string())
}

fn home() -> Result<PathBuf, Failure> {
    let home = config::home().map_err(|cause| Failure::new(Exit::Config, cause))?;
    Ok(std::path::absolute(home)?)
}

/// What the Git server has to know of the backup settings.
#[derive(Deserialize)]
struct Recovery {
    data: PathBuf,
    ledger: PathBuf,
    state: PathBuf,
}

impl Recovery {
    fn read() -> Result<Option<Self>, Failure> {
        let Some(path) = env::var_os("PSYCHE_RECOVERY").filter(|path| !path.is_empty()) else {
            return Ok(None);
        };
        let wrong = || Failure::new(Exit::Config, "PSYCHE_RECOVERY cannot be read");
        let text = fs::read(path).map_err(|_| wrong())?;
        serde_json::from_slice(&text).map(Some).map_err(|_| wrong())
    }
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
        if link && fs::read_link(&before)? != to {
            fs::remove_file(&before)?;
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
    home().is_ok_and(there)
        || Recovery::read().is_ok_and(|set| set.is_some_and(|set| there(set.data)))
}

/// The repositories, with the hold that keeps their database running.
pub(crate) struct Server {
    pub service: Service,
    _database: Database,
}

impl Server {
    pub async fn open() -> Result<Self, Failure> {
        let invalid = |_| Failure::new(Exit::Config, database::INVALID);
        let setting = match env::var_os(database::SETTING) {
            Some(text) => text.into_string().map_err(invalid)?,
            None => database::MANAGED.into(),
        };
        let forge = match Recovery::read()? {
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
        let database = Database::open(&setting).await?;
        let config = Database::config(database.address())?;
        Ok(Self {
            service: Service::open(forge, config).await.map_err(failed)?,
            _database: database,
        })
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
            let forge = &self.service.forge;
            forge.clone_into(&mut db, repo, branch, folder).await?;
            git(folder, &["config", ORIGIN, repo]).await?;
        } else if origin(folder).await.as_deref() == Some(repo) {
            let source = self.service.forge.folder(&mut db, repo).await?;
            let source = std::path::absolute(source)?;
            let args = ["fetch", "--quiet", "--prune", "--no-write-fetch-head", "--"];
            let heads = "+refs/heads/*:refs/remotes/origin/*";
            let source = source.to_string_lossy();
            git(folder, &[&args[..], &[&source, heads]].concat()).await?;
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

async fn origin(folder: &Path) -> Option<String> {
    git(folder, &["config", "--local", ORIGIN]).await.ok()
}

/// The person's own Git, in a folder of theirs.
async fn run(folder: &Path, args: &[&str]) -> std::io::Result<Output> {
    tokio::process::Command::new("git")
        .current_dir(folder)
        .env("GIT_TERMINAL_PROMPT", "0")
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
