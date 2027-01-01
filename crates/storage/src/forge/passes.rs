// SPDX-License-Identifier: AGPL-3.0-only
//! Who is asking. A pass is a word that opens one branch, one repository or all.
use super::{Forge, ForgeError, Kind, Repository, area::branch_name};
use crate::recovery::digest;
use serde::Serialize;
use tokio_postgres::Client;
use uuid::Uuid;

type Result<T> = std::result::Result<T, ForgeError>;

/// A person or program, and how far it may go.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Caller {
    /// Written beside everything it does.
    pub name: String,
    /// The one repository it may see. `None` for all.
    pub repository: Option<String>,
    /// The one branch it may push. It decides about no merge then.
    pub branch: Option<String>,
    /// Whether it may move the trunk of a program without a merge.
    pub owner: bool,
}

impl Caller {
    pub fn owner(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            repository: None,
            branch: None,
            owner: true,
        }
    }

    /// Everything but moving the trunk of a program past a merge.
    pub fn member(name: impl Into<String>) -> Self {
        Self {
            owner: false,
            ..Self::owner(name)
        }
    }

    /// One job: it reads a repository and pushes one branch of it.
    pub fn worker(
        name: impl Into<String>,
        repository: impl Into<String>,
        branch: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            repository: Some(repository.into()),
            branch: Some(branch.into()),
            owner: false,
        }
    }

    pub(super) fn may_see(&self, repo: &str) -> Result<()> {
        match &self.repository {
            Some(only) if only != repo => Err(ForgeError::Forbidden("this repository")),
            _ => Ok(()),
        }
    }

    pub(super) fn may_move(&self, repo: &Repository, branch: &str) -> Result<()> {
        self.may_see(&repo.name)?;
        if self.branch.as_ref().is_some_and(|only| only != branch) {
            return Err(ForgeError::Forbidden("this branch"));
        }
        if !self.owner && repo.kind == Kind::Code && branch == repo.trunk {
            return Err(ForgeError::Forbidden(
                "a change to this branch without a pull request",
            ));
        }
        Ok(())
    }

    /// Whether it may review, merge and set up.
    pub(super) fn may_decide(&self, repo: &str) -> Result<()> {
        self.may_see(repo)?;
        match self.branch {
            Some(_) => Err(ForgeError::Forbidden("decisions about the repository")),
            None => Ok(()),
        }
    }
}

impl Forge {
    /// Make a pass and return its word, which is kept nowhere. Making one of the
    /// same name again replaces it.
    pub async fn grant(
        &self,
        db: &Client,
        name: &str,
        repository: Option<&str>,
        branch: Option<&str>,
    ) -> Result<String> {
        if name.trim().is_empty() || name.contains(char::is_control) {
            return Err(ForgeError::Invalid("a pass needs a name".into()));
        }
        if let Some(repo) = repository {
            self.repository(db, repo).await?;
        }
        if let Some(branch) = branch {
            branch_name(branch)?;
            if repository.is_none() {
                let why = "name the repository of the branch";
                return Err(ForgeError::Invalid(why.into()));
            }
        }
        let word = format!("psf_{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        db.execute(
            "INSERT INTO psyche_forge.passes(digest,name,repository,branch) VALUES ($1,$2,$3,$4)
             ON CONFLICT (name) DO UPDATE SET digest=excluded.digest,
                 repository=excluded.repository, branch=excluded.branch, made=now()",
            &[
                &digest(word.as_bytes()).to_string(),
                &name,
                &repository,
                &branch,
            ],
        )
        .await?;
        Ok(word)
    }

    pub async fn revoke(&self, db: &Client, name: &str) -> Result<()> {
        let sql = "DELETE FROM psyche_forge.passes WHERE name=$1";
        match db.execute(sql, &[&name]).await? {
            0 => Err(ForgeError::Missing(format!("pass {name}"))),
            _ => Ok(()),
        }
    }

    pub async fn passes(&self, db: &Client) -> Result<Vec<Caller>> {
        let sql = "SELECT name,repository,branch FROM psyche_forge.passes ORDER BY name";
        db.query(sql, &[]).await?.iter().map(caller).collect()
    }

    pub(super) async fn admitted(&self, db: &Client, word: &str) -> Result<Option<Caller>> {
        let sql = "SELECT name,repository,branch FROM psyche_forge.passes WHERE digest=$1";
        let digest = digest(word.as_bytes()).to_string();
        let row = db.query_opt(sql, &[&digest]).await?;
        row.as_ref().map(caller).transpose()
    }
}

fn caller(row: &tokio_postgres::Row) -> Result<Caller> {
    let (repository, branch): (Option<String>, Option<String>) = (row.try_get(1)?, row.try_get(2)?);
    Ok(Caller {
        name: row.try_get(0)?,
        owner: repository.is_none(),
        repository,
        branch,
    })
}
