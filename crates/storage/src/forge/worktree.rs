// SPDX-License-Identifier: AGPL-3.0-only
use super::{
    Forge, Locked, Scratch, View, clone, diff, git,
    history::oid,
    large::{Large, Staged},
    name, path,
    pointer::Pointer,
    publish,
};
use crate::recovery::{Error, Result};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};
use tokio::io::AsyncWriteExt as _;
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

    fn staged(&self) -> Staged {
        Staged(self.tmp.0.join("large"))
    }

    /// Git gets a pointer for a file of this size.
    fn large(&self, size: u64) -> bool {
        let large = self.forge.large.as_ref();
        large.is_some_and(|large| size > large.threshold.bytes())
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
            if self.large(bytes.len() as u64) {
                // The history holds only this, and it goes the same way.
                let pointer = Pointer::own(&crate::recovery::digest(bytes), bytes.len() as u64);
                guard.bind(seat, row.try_get(0)?, pointer.text().as_bytes())?;
            }
        }
        self.save(file_name, bytes, &guard)
    }

    fn save(&self, file_name: &str, bytes: &[u8], guard: &Locked) -> Result<()> {
        file(file_name)?;
        if guard.blocked.contains(bytes) {
            return Err(Error::Ledger);
        }
        if self.large(bytes.len() as u64) {
            return self.point(file_name, bytes, guard);
        }
        self.place(file_name, bytes)
    }

    fn place(&self, file_name: &str, bytes: &[u8]) -> Result<()> {
        let dest = self.work().join(file_name);
        fs::create_dir_all(dest.parent().unwrap())?;
        fs::write(dest, bytes)?;
        Ok(())
    }

    /// Write independent content from a file of any size, without holding it in
    /// memory.
    pub fn write_file(&self, file_name: &str, source: &Path) -> Result<()> {
        let source = fs::File::open(source)?;
        let guard = self.lock()?;
        file(file_name)?;
        if !self.large(source.metadata()?.len()) {
            let mut bytes = Vec::new();
            (&source).read_to_end(&mut bytes)?;
            return self.save(file_name, &bytes, &guard);
        }
        self.point(file_name, source, &guard)
    }

    /// Keep the bytes beside the worktree and put a pointer in their place. Both
    /// the whole content and its pointer can have been withdrawn.
    fn point(&self, file_name: &str, bytes: impl Read, guard: &Locked) -> Result<()> {
        let staged = self.staged();
        let (pointer, _) = staged.add(bytes)?;
        let (sha256, size) = pointer.stored().ok_or_else(super::invalid)?;
        let kept = staged.0.join(sha256.to_string());
        let mut start = Vec::new();
        fs::File::open(&kept)?.take(64).read_to_end(&mut start)?;
        let text = pointer.text();
        if guard.blocked.is(&start, size, sha256) || guard.blocked.contains(text.as_bytes()) {
            fs::remove_file(kept)?;
            return Err(Error::Ledger);
        }
        self.place(file_name, text.as_bytes())
    }

    /// The content of a file, also of one that Git only points to.
    pub async fn read(&self, file_name: &str) -> Result<Vec<u8>> {
        file(file_name)?;
        let bytes = {
            let _guard = self.lock()?;
            fs::read(self.work().join(file_name))?
        };
        self.follow(bytes).await
    }

    /// As [`Self::read`], into a file and piece by piece.
    pub async fn read_into(&self, file_name: &str, out: &mut tokio::fs::File) -> Result<()> {
        file(file_name)?;
        // A long copy must not keep a withdrawal waiting for the ledger.
        drop(self.lock()?);
        let source = self.work().join(file_name);
        if fs::metadata(&source)?.len() <= super::pointer::LONGEST
            && let Some((large, pointer)) = self.pointer(&fs::read(&source)?)
        {
            return self.fetch(large, &pointer, out).await;
        }
        tokio::io::copy(&mut tokio::fs::File::open(source).await?, out).await?;
        out.flush().await?;
        Ok(())
    }

    pub async fn show(&self, commit: &str, file_name: &str) -> Result<Vec<u8>> {
        file(file_name)?;
        oid(commit.as_bytes())?;
        let bytes = {
            let _guard = self.lock()?;
            git(
                &self.work(),
                &["show", &format!("{commit}:{file_name}")],
                b"",
            )?
        };
        self.follow(bytes).await
    }

    fn pointer(&self, bytes: &[u8]) -> Option<(&Large, Pointer)> {
        let pointer = Pointer::parse(bytes).filter(|pointer| pointer.stored().is_some())?;
        Some((self.forge.large.as_ref()?, pointer))
    }

    /// The bytes behind a pointer, or the same bytes if they are none.
    async fn follow(&self, bytes: Vec<u8>) -> Result<Vec<u8>> {
        let Some((large, pointer)) = self.pointer(&bytes) else {
            return Ok(bytes);
        };
        let path = self.tmp.0.join(format!("read-{}", Uuid::new_v4()));
        let mut file = tokio::fs::File::create_new(&path).await?;
        let found = self.fetch(large, &pointer, &mut file).await;
        let bytes = found.and_then(|()| Ok(fs::read(&path)?));
        fs::remove_file(path)?;
        bytes
    }

    /// What this worktree wrote has not reached the store before a push.
    async fn fetch(
        &self,
        large: &Large,
        pointer: &Pointer,
        out: &mut tokio::fs::File,
    ) -> Result<()> {
        let Some(staged) = self.staged().open(pointer)? else {
            return large.read(pointer, out).await;
        };
        tokio::io::copy(&mut tokio::fs::File::from_std(staged), out).await?;
        out.flush().await?;
        Ok(())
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
        if let Some(large) = &self.forge.large {
            // A long upload must not keep a transaction open.
            let staged = self.staged();
            let find = |pointer: &Pointer| staged.find(&pointer.stored()?.0);
            large.bring(&self.repo, &dest, find).await?;
        }
        let tx = db.transaction().await?;
        let lock = "SELECT FROM psyche_forge.repositories WHERE name=$1 FOR UPDATE";
        tx.execute(lock, &[&self.repo]).await?;
        self.forge.hold(&self.repo, &dest).await?;
        publish(&tx, old, next, &dest, rewritten).await?;
        #[cfg(unix)]
        self.forge.note(&tx, &self.repo, old).await?;
        tx.commit().await?;
        // The push is out. A row too many only keeps an object for longer.
        let _ = self.forge.settle(db, &self.repo).await;
        Ok(())
    }
}
