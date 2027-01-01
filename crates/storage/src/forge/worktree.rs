// SPDX-License-Identifier: AGPL-3.0-only
use super::{Forge, Locked, Scratch, View, clone, diff, git, history::oid, name, path, publish};
use crate::recovery::{Error, Result};
use std::{fs, path::PathBuf};
use tokio_postgres::Client;
use uuid::Uuid;

/// A private checkout, with its own index and object database. Reopen it after
/// a withdrawal. An older checkout must never push the old ancestry back.
pub struct Worktree {
    forge: Forge,
    repo: String,
    branch: String,
    blocked: crate::recovery::ledger::Blocked,
    tmp: Scratch,
}

impl Forge {
    /// Set from to create a branch, or leave it unset to edit an existing one.
    pub async fn checkout(
        &self,
        db: &Client,
        repo: &str,
        branch: &str,
        from: Option<&str>,
    ) -> Result<Worktree> {
        name(branch)?;
        let start = from.unwrap_or(branch);
        name(start)?;
        let mut guard = self.guard(db).await?;
        let tmp = Scratch::new(&self.root)?;
        let View { dir, .. } = self.view(db, repo, &guard, &tmp).await?;
        let work = tmp.0.join("work");
        clone(&dir, &work, start)?;
        if from.is_some() {
            git(&work, &["switch", "-c", branch], b"")?;
        }
        Ok(Worktree {
            forge: self.clone(),
            repo: repo.to_owned(),
            branch: branch.to_owned(),
            blocked: std::mem::take(&mut guard.blocked),
            tmp,
        })
    }
}

fn file(value: &str) -> Result<()> {
    for (depth, part) in value.split('/').enumerate() {
        if depth > super::MAX_DEPTH {
            return Err(super::invalid());
        }
        name(part)?;
    }
    Ok(())
}

impl Worktree {
    fn work(&self) -> PathBuf {
        self.tmp.0.join("work")
    }

    fn check(&self, guard: &Locked) -> Result<()> {
        if guard.blocked != self.blocked {
            return Err(Error::Ledger);
        }
        Ok(())
    }

    fn lock(&self) -> Result<Locked> {
        let guard = self.forge.log()?.lock()?;
        self.check(&guard)?;
        Ok(guard)
    }

    /// Write independent content. Use write_from for anything derived from a seat.
    pub fn write(&self, file_name: &str, bytes: &[u8]) -> Result<()> {
        let guard = self.lock()?;
        self.save(file_name, bytes, &guard)
    }

    /// Attach the source and all its ancestors before making the bytes available.
    pub async fn write_from(
        &self,
        db: &Client,
        file_name: &str,
        bytes: &[u8],
        seat: &str,
        source: &str,
    ) -> Result<()> {
        let mut guard = self.forge.guard(db).await?;
        self.check(&guard)?;
        file(file_name)?;
        let roots = db
            .query(include_str!("ancestors.sql"), &[&seat, &source])
            .await?;
        if roots.is_empty() || roots.iter().any(|r| !r.get::<_, bool>(1)) {
            return Err(Error::Ledger);
        }
        for row in roots {
            guard.bind(seat, row.try_get(0)?, bytes)?;
        }
        self.save(file_name, bytes, &guard)
    }

    fn save(&self, file_name: &str, bytes: &[u8], guard: &Locked) -> Result<()> {
        file(file_name)?;
        if guard.blocked.contains(bytes) {
            return Err(Error::Ledger);
        }
        let work = self.work();
        let dest = work.join(file_name);
        fs::create_dir_all(dest.parent().unwrap())?;
        fs::write(dest, bytes)?;
        Ok(())
    }

    pub fn read(&self, file_name: &str) -> Result<Vec<u8>> {
        file(file_name)?;
        let _guard = self.lock()?;
        Ok(fs::read(self.work().join(file_name))?)
    }

    pub fn show(&self, commit: &str, file_name: &str) -> Result<Vec<u8>> {
        file(file_name)?;
        oid(commit.as_bytes())?;
        let _guard = self.lock()?;
        git(
            &self.work(),
            &["show", &format!("{commit}:{file_name}")],
            b"",
        )
    }

    pub fn diff(&self, base: &str, head: &str) -> Result<String> {
        let _guard = self.lock()?;
        diff(&self.work(), base, head)
    }

    fn tip(&self) -> Result<String> {
        Ok(oid(&git(&self.work(), &["rev-parse", "HEAD"], b"")?)?.to_owned())
    }

    pub fn head(&self) -> Result<String> {
        let _guard = self.lock()?;
        self.tip()
    }

    pub fn commit(&mut self) -> Result<String> {
        let _guard = self.lock()?;
        git(&self.work(), &["add", "--all"], b"")?;
        git(&self.work(), &["commit", "-m", "Save changes"], b"")?;
        self.tip()
    }

    pub fn revert(&mut self, commit: &str) -> Result<()> {
        oid(commit.as_bytes())?;
        let _guard = self.lock()?;
        // Only restore entire known blobs. A three-way merge could create an
        // untracked derivative or leave conflict markers for the next commit.
        let work = self.work();
        if !git(&work, &["status", "--porcelain"], b"")?.is_empty() {
            return Err(Error::Busy);
        }
        let parent = format!("{commit}^");
        git(&work, &["merge-base", "--is-ancestor", commit, "HEAD"], b"")?;
        let changed = git(
            &work,
            &[
                "diff",
                "--name-only",
                "-z",
                "--no-renames",
                &parent,
                commit,
                "--",
            ],
            b"",
        )?;
        for file in changed.split(|&b| b == 0).filter(|s| !s.is_empty()) {
            let file = std::str::from_utf8(file).map_err(|_| Error::Registration)?;
            git(&work, &["diff", "--quiet", commit, "HEAD", "--", file], b"")?;
        }
        if let Err(error) = git(&work, &["revert", "--no-edit", commit], b"") {
            let _ = git(&work, &["revert", "--abort"], b"");
            return Err(error);
        }
        Ok(())
    }

    /// Push to a private successor. PostgreSQL publishes the whole generation
    /// in one row change. A snapshot already reading the old row retains its Git history.
    pub async fn push(&self, db: &mut Client) -> std::result::Result<(), super::ForgeError> {
        let guard = self.forge.guard(db).await?;
        self.check(&guard)?;
        let tmp = Scratch::new(&self.forge.root)?;
        let View {
            id: old,
            dir,
            rewritten,
        } = self.forge.view(db, &self.repo, &guard, &tmp).await?;
        let next = Uuid::new_v4();
        let dest = std::path::absolute(self.forge.root.join(next.to_string()))?;
        git(
            &dir,
            &["clone", "--bare", "--no-local", "--", ".", path(&dest)?],
            b"",
        )?;
        git(&dest, &["config", "--unset-all", "remote.origin.url"], b"")?;
        git(
            &self.work(),
            &[
                "push",
                path(&dest)?,
                &format!("HEAD:refs/heads/{}", self.branch),
            ],
            b"",
        )?;
        let tx = db.transaction().await?;
        publish(&tx, old, next, &dest, rewritten).await?;
        #[cfg(unix)]
        self.forge.note(&tx, &self.repo, old).await?;
        tx.commit().await?;
        Ok(())
    }
}
