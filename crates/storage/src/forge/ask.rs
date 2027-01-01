// SPDX-License-Identifier: AGPL-3.0-only
//! Every question and order the server takes, in one form for the command line,
//! the network and the tool of an agent.
use super::{Caller, Forge, ForgeError, Kind};
use crate::recovery::Error;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio_postgres::{Client, Config, NoTls};

type Result<T> = std::result::Result<T, ForgeError>;

/// The branches, issues and pull requests are those of `repo`. A `commit` is
/// always the full ID.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "snake_case", deny_unknown_fields)]
pub enum Ask {
    Repositories {},
    Create {
        repo: String,
        kind: Kind,
    },
    /// The names of the checks that a merge needs, such as `tests`. `approval` asks
    /// for a reviewer.
    Require {
        repo: String,
        checks: Vec<String>,
    },
    Branches {
        repo: String,
    },
    Log {
        repo: String,
        at: Option<String>,
        path: Option<String>,
        limit: Option<usize>,
    },
    Files {
        repo: String,
        at: Option<String>,
        folder: Option<String>,
    },
    Read {
        repo: String,
        path: String,
        at: Option<String>,
    },
    /// `expected` is the version that was read, or nothing for a new file.
    Write {
        repo: String,
        path: String,
        text: String,
        expected: Option<String>,
        branch: Option<String>,
        message: Option<String>,
    },
    Delete {
        repo: String,
        path: String,
        expected: String,
        branch: Option<String>,
        message: Option<String>,
    },
    /// Bring back what this commit deleted.
    Restore {
        repo: String,
        commit: String,
    },
    OpenIssue {
        repo: String,
        title: String,
        #[serde(default)]
        body: String,
        card: Option<String>,
    },
    Issues {
        repo: String,
        state: Option<String>,
    },
    Issue {
        repo: String,
        number: i64,
    },
    Comment {
        repo: String,
        number: i64,
        text: String,
    },
    Close {
        repo: String,
        number: i64,
    },
    Reopen {
        repo: String,
        number: i64,
    },
    OpenPull {
        repo: String,
        branch: String,
        title: String,
        #[serde(default)]
        body: String,
        base: Option<String>,
        #[serde(default)]
        closes: Vec<i64>,
    },
    Pulls {
        repo: String,
        state: Option<String>,
    },
    Pull {
        repo: String,
        number: i64,
    },
    Diff {
        repo: String,
        number: i64,
    },
    Check {
        repo: String,
        commit: String,
        name: String,
        passed: bool,
        #[serde(default)]
        detail: String,
    },
    Review {
        repo: String,
        number: i64,
        commit: String,
        approve: bool,
        #[serde(default)]
        note: String,
    },
    Merge {
        repo: String,
        number: i64,
        commit: String,
    },
    /// The versions of research documents after this number.
    Versions {
        #[serde(default)]
        after: i64,
        limit: Option<i64>,
    },
    /// The exact version of a document that a memory names as its source.
    Source {
        source: String,
    },
}

/// The repositories with the database they are in.
#[derive(Clone)]
pub struct Service {
    pub forge: Forge,
    pub(super) database: Config,
}

impl Service {
    pub fn new(forge: Forge, database: Config) -> Self {
        Self { forge, database }
    }

    /// The same as [`Self::new`], with everything an installation needs in place.
    pub async fn open(forge: Forge, database: Config) -> Result<Self> {
        let service = Self::new(forge, database);
        let mut db = service.connect().await?;
        let there = "SELECT to_regclass('psyche_forge.passes') IS NOT NULL";
        if !db.query_one(there, &[]).await?.try_get::<_, bool>(0)? {
            Forge::prepare(&db).await?;
        }
        service.forge.furnish(&mut db).await?;
        service.forge.sweep(&db).await?;
        Ok(service)
    }

    pub async fn connect(&self) -> Result<Client> {
        let (client, driver) = self.database.connect(NoTls).await.map_err(Error::from)?;
        tokio::spawn(driver);
        Ok(client)
    }

    /// Do one thing for `caller`. What comes back is what a person would read.
    pub async fn ask(&self, caller: &Caller, ask: Ask) -> Result<Value> {
        let db = &mut self.connect().await?;
        let forge = &self.forge;
        if let Some(repo) = ask.repo() {
            caller.may_see(repo)?;
        }
        Ok(match ask {
            Ask::Repositories {} => {
                let mut list = forge.repositories(db).await?;
                list.retain(|repo| caller.may_see(&repo.name).is_ok());
                json!(list)
            }
            Ask::Create { repo, kind } => {
                caller.may_decide(&repo)?;
                forge.create(db, &repo, kind, None).await?;
                json!(forge.repository(db, &repo).await?)
            }
            Ask::Require { repo, checks } => {
                caller.may_decide(&repo)?;
                forge.require(db, &repo, &checks).await?;
                json!(forge.repository(db, &repo).await?)
            }
            Ask::Branches { repo } => {
                let list = forge.branches(db, &repo).await?;
                let each = |(name, commit)| json!({ "branch": name, "commit": commit });
                list.into_iter().map(each).collect()
            }
            Ask::Log {
                repo,
                at,
                path,
                limit,
            } => {
                let (at, path) = (at.as_deref(), path.as_deref());
                json!(
                    forge
                        .history(db, &repo, at, path, limit.unwrap_or(20))
                        .await?
                )
            }
            Ask::Files { repo, at, folder } => {
                json!(
                    forge
                        .list(db, &repo, at.as_deref(), folder.as_deref())
                        .await?
                )
            }
            Ask::Read { repo, path, at } => {
                let found = forge.read(db, &repo, &path, at.as_deref()).await?;
                let text = text(found.bytes, &repo, &path)?;
                json!({ "text": text, "version": found.version, "commit": found.commit })
            }
            Ask::Write {
                repo,
                path,
                text,
                expected,
                branch,
                message,
            } => {
                let (branch, message) = (branch.as_deref(), message.as_deref());
                let (bytes, expected) = (Some(text.as_bytes()), expected.as_deref());
                let (version, commit) = forge
                    .write(db, caller, &repo, branch, &path, bytes, expected, message)
                    .await?;
                json!({ "version": version, "commit": commit })
            }
            Ask::Delete {
                repo,
                path,
                expected,
                branch,
                message,
            } => {
                let (branch, message) = (branch.as_deref(), message.as_deref());
                let expected = Some(expected.as_str());
                let (_, commit) = forge
                    .write(db, caller, &repo, branch, &path, None, expected, message)
                    .await?;
                json!({ "commit": commit, "undo": { "do": "restore", "repo": repo, "commit": commit } })
            }
            Ask::Restore { repo, commit } => {
                let (files, commit) = forge.restore(db, caller, &repo, &commit).await?;
                json!({ "files": files, "commit": commit })
            }
            Ask::OpenIssue {
                repo,
                title,
                body,
                card,
            } => {
                let card = card.as_deref();
                let number = forge
                    .open_issue(db, caller, &repo, &title, &body, card)
                    .await?;
                json!({ "number": number })
            }
            Ask::Issues { repo, state } => {
                json!(forge.items(db, &repo, false, state.as_deref()).await?)
            }
            Ask::Issue { repo, number } => json!(forge.issue(db, &repo, number).await?),
            Ask::Comment { repo, number, text } => {
                forge.remark(db, caller, &repo, number, &text).await?;
                json!(forge.issue(db, &repo, number).await?)
            }
            Ask::Close { repo, number } => {
                forge.set_open(db, caller, &repo, number, false).await?;
                json!({ "number": number, "state": "closed" })
            }
            Ask::Reopen { repo, number } => {
                forge.set_open(db, caller, &repo, number, true).await?;
                json!({ "number": number, "state": "open" })
            }
            Ask::OpenPull {
                repo,
                branch,
                title,
                body,
                base,
                closes,
            } => {
                let base = base.as_deref();
                let number = forge
                    .open_pull(db, caller, &repo, &branch, base, &title, &body, &closes)
                    .await?;
                json!(forge.pull(db, &repo, number).await?)
            }
            Ask::Pulls { repo, state } => {
                json!(forge.items(db, &repo, true, state.as_deref()).await?)
            }
            Ask::Pull { repo, number } => json!(forge.pull(db, &repo, number).await?),
            Ask::Diff { repo, number } => json!(forge.diff(db, &repo, number).await?),
            Ask::Check {
                repo,
                commit,
                name,
                passed,
                detail,
            } => {
                forge
                    .record_check(db, caller, &repo, &commit, &name, passed, &detail)
                    .await?;
                json!({ "commit": commit, "name": name, "passed": passed })
            }
            Ask::Review {
                repo,
                number,
                commit,
                approve,
                note,
            } => {
                forge
                    .review(db, caller, &repo, number, &commit, approve, &note)
                    .await?;
                json!(forge.pull(db, &repo, number).await?)
            }
            Ask::Merge {
                repo,
                number,
                commit,
            } => json!(forge.merge(db, caller, &repo, number, &commit).await?),
            Ask::Versions { after, limit } => {
                let only = caller.repository.as_deref();
                let list = forge
                    .versions(db, only, after, limit.unwrap_or(100))
                    .await?;
                let each = |version: super::Version| {
                    let (document, source) = (version.document(), version.source());
                    json!({ "version": version, "document": document, "source": source })
                };
                list.into_iter().map(each).collect()
            }
            Ask::Source { source } => {
                let version = forge.version_of(db, &source).await?;
                caller.may_see(&version.repository)?;
                let text = match &version.blob {
                    None => None,
                    Some(_) => {
                        let (repo, path) = (&version.repository, &version.path);
                        let found = forge.read(db, repo, path, Some(&version.commit)).await?;
                        Some(text(found.bytes, repo, path)?)
                    }
                };
                json!({ "version": version, "text": text })
            }
        })
    }
}

fn text(bytes: Vec<u8>, repo: &str, path: &str) -> Result<String> {
    String::from_utf8(bytes)
        .map_err(|_| ForgeError::Invalid(format!("{path} is not text; clone {repo} to use it")))
}

impl Ask {
    /// The repository it is about, if it is about one.
    pub fn repo(&self) -> Option<&str> {
        match self {
            Self::Repositories {} | Self::Versions { .. } | Self::Source { .. } => None,
            Self::Create { repo, .. }
            | Self::Require { repo, .. }
            | Self::Branches { repo }
            | Self::Log { repo, .. }
            | Self::Files { repo, .. }
            | Self::Read { repo, .. }
            | Self::Write { repo, .. }
            | Self::Delete { repo, .. }
            | Self::Restore { repo, .. }
            | Self::OpenIssue { repo, .. }
            | Self::Issues { repo, .. }
            | Self::Issue { repo, .. }
            | Self::Comment { repo, .. }
            | Self::Close { repo, .. }
            | Self::Reopen { repo, .. }
            | Self::OpenPull { repo, .. }
            | Self::Pulls { repo, .. }
            | Self::Pull { repo, .. }
            | Self::Diff { repo, .. }
            | Self::Check { repo, .. }
            | Self::Review { repo, .. }
            | Self::Merge { repo, .. } => Some(repo),
        }
    }

    /// Whether it only looks.
    pub fn reads(&self) -> bool {
        matches!(
            self,
            Self::Repositories {}
                | Self::Branches { .. }
                | Self::Log { .. }
                | Self::Files { .. }
                | Self::Read { .. }
                | Self::Issues { .. }
                | Self::Issue { .. }
                | Self::Pulls { .. }
                | Self::Pull { .. }
                | Self::Diff { .. }
                | Self::Versions { .. }
                | Self::Source { .. }
        )
    }
}
