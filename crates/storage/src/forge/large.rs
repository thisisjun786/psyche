// SPDX-License-Identifier: AGPL-3.0-only
//! Files too large for the history. A worktree commits a pointer in their place
//! and keeps the bytes beside it until a push brings them to the large-file store.
use super::{
    Error, Forge, ForgeError, Result, command,
    folder::Beside,
    git, invalid,
    pointer::{self, Pointer},
};
use crate::large_files::{
    Bucket, LARGEST, LargeFilesError, Sha256, StoreError,
    catalog::{About, Catalog, CatalogError, Holder, Kind, pieces},
};
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::io::AsyncWriteExt as _;
use tokio_postgres::Client;

/// From which size on Git gets a pointer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Threshold(u64);

impl Threshold {
    /// 1 to 14 MiB. `None` outside of that.
    #[must_use]
    pub fn mebibytes(mebibytes: u64) -> Option<Self> {
        (1..=14)
            .contains(&mebibytes)
            .then_some(Self(mebibytes << 20))
    }

    #[must_use]
    pub fn bytes(self) -> u64 {
        self.0
    }
}

impl Default for Threshold {
    fn default() -> Self {
        Self(8 << 20)
    }
}

#[derive(Clone)]
pub(super) struct Large {
    pub catalog: Arc<Catalog>,
    pub threshold: Threshold,
}

impl Large {
    pub fn holder(repo: &str) -> Holder<'_> {
        // A repository belongs to the installation, as the catalog of the Forge does.
        Holder {
            kind: Kind::Forge,
            owner: "",
            id: repo,
        }
    }

    /// Bring what `find` has of the bytes that this history points to into the
    /// store. Returns what was brought.
    pub async fn bring(
        &self,
        repo: &str,
        dir: &Path,
        find: impl Fn(&Pointer) -> Option<PathBuf>,
    ) -> Result<Vec<(Sha256, PathBuf)>> {
        let held = self.catalog.held(Self::holder(repo)).await?;
        let mut brought = Vec::new();
        for pointer in pointed(dir).await? {
            let sha256 = pointer.named()?;
            let Some(path) = find(&pointer) else { continue };
            if held.get(&sha256) != Some(&pointer.size) {
                let file = tokio::fs::File::open(&path).await?;
                let files = self.catalog.files();
                files
                    .store(Bucket::Files, &sha256, pointer.size, file)
                    .await
                    .map_err(mismatch)?;
            }
            brought.push((sha256, path));
        }
        Ok(brought)
    }

    async fn has(&self, (sha256, size): &(Sha256, u64)) -> Result<bool> {
        match self
            .catalog
            .files()
            .holds(Bucket::Files, sha256, *size)
            .await
        {
            Err(LargeFilesError::SizeMismatch) => Ok(false),
            found => Ok(found?),
        }
    }

    /// Keep the bytes of one file and return the pointer that stands for it.
    pub async fn put(&self, bytes: &[u8]) -> Result<Pointer> {
        let files = self.catalog.files();
        let (sha256, size) = files.add(Bucket::Files, &mut pieces(bytes.into())).await?;
        Ok(Pointer::own(&sha256, size))
    }

    /// The bytes behind a pointer, from the store.
    pub async fn read(&self, pointer: &Pointer, out: &mut tokio::fs::File) -> Result<()> {
        let files = self.catalog.files();
        files
            .read_into(Bucket::Files, &pointer.named()?, pointer.size, out)
            .await
            .map_err(mismatch)?;
        out.flush().await?;
        Ok(())
    }
}

fn mismatch(error: StoreError) -> Error {
    match error {
        StoreError::Store(error) => error.into(),
        StoreError::Missing(sha256) | StoreError::Differs(sha256) => {
            Error::Mismatch(format!("large file {sha256}"))
        }
    }
}

/// Every pointer that any blob of this repository is.
async fn pointed(dir: &Path) -> Result<Vec<Pointer>> {
    let dir = dir.to_owned();
    let found = tokio::task::spawn_blocking(move || look(&dir)).await;
    found.map_err(io::Error::from)?
}

fn look(dir: &Path) -> Result<Vec<Pointer>> {
    let all = [
        "cat-file",
        "--batch-all-objects",
        "--unordered",
        "--batch-check=%(objectname)",
    ];
    let found = pointer::among(
        |args| {
            let mut git = command(dir);
            git.args(args);
            git
        },
        &[&all],
    )?;
    Ok(found.into_iter().collect())
}

/// The bytes of large files that a folder wrote and has not pushed.
pub(super) struct Staged(pub PathBuf);

impl Staged {
    pub fn find(&self, sha256: &Sha256) -> Option<PathBuf> {
        let path = self.0.join(sha256.to_string());
        path.is_file().then_some(path)
    }

    pub fn open(&self, pointer: &Pointer) -> io::Result<Option<fs::File>> {
        let found = pointer.stored().and_then(|(sha256, _)| self.find(&sha256));
        found.map(fs::File::open).transpose()
    }

    /// Copy the bytes in, piece by piece, and name them by their hash. Also says
    /// whether they are new here.
    pub fn add(&self, bytes: impl Read) -> Result<(Pointer, bool)> {
        fs::create_dir_all(&self.0)?;
        // Another Git can work in the same folder.
        let partial = self.0.join(format!("partial-{}", uuid::Uuid::new_v4()));
        let added = self.copy(bytes, &partial);
        if added.is_err() {
            let _ = fs::remove_file(partial);
        }
        added
    }

    fn copy(&self, mut bytes: impl Read, partial: &Path) -> Result<(Pointer, bool)> {
        use sha2::Digest as _;
        let mut file = fs::File::create_new(partial)?;
        let (mut hasher, mut size) = (sha2::Sha256::new(), 0);
        let mut chunk = vec![0; crate::large_files::CHUNK];
        loop {
            let read = bytes.read(&mut chunk)?;
            if read == 0 {
                break;
            }
            size += read as u64;
            if size > LARGEST {
                return Err(crate::large_files::TakeError::TooLarge.into());
            }
            hasher.update(&chunk[..read]);
            file.write_all(&chunk[..read])?;
        }
        let sha256 = Sha256(hasher.finalize().into());
        let new = self.find(&sha256).is_none();
        fs::rename(partial, self.0.join(sha256.to_string()))?;
        Ok((Pointer::own(&sha256, size), new))
    }
}

impl Forge {
    /// Commit a pointer for every file above `threshold` and keep its bytes in
    /// the large-file store. Without this every file goes into the history.
    #[must_use]
    pub fn with_large_files(mut self, catalog: Arc<Catalog>, threshold: Threshold) -> Self {
        self.large = Some(Large { catalog, threshold });
        self
    }

    /// Record that `repo` needs every object the history in `dir` points to. Call
    /// it before that history counts, so that none points to what is not there.
    pub(super) async fn hold(&self, repo: &str, dir: &Path) -> std::result::Result<(), ForgeError> {
        let Some(large) = &self.large else {
            return Ok(());
        };
        let holder = Large::holder(repo);
        let known = large.catalog.held(holder).await.map_err(Error::from)?;
        let mut objects = Vec::new();
        for pointer in pointed(dir).await? {
            let object = (pointer.named()?, pointer.size);
            if known.get(&object.0) == Some(&object.1) {
                continue;
            }
            // Git LFS files of a repository that came from elsewhere can be there
            // alone. What its client sent to this server is in the store.
            if pointer.stored().is_none() && !large.has(&object).await? {
                continue;
            }
            objects.push(object);
        }
        let held = large.catalog.record(holder, About::default(), &objects);
        held.await.map_err(|error| match error {
            CatalogError::Bytes(StoreError::Missing(sha256)) => {
                ForgeError::Invalid(format!("the large-file store has no file {sha256}"))
            }
            error => Error::from(error).into(),
        })
    }

    /// Let go of what the history of `repo` no longer points to. Only a history
    /// that was rewritten after a withdrawal leaves something out.
    pub(super) async fn settle(&self, db: &mut Client, repo: &str) -> Result<()> {
        let Some(large) = &self.large else {
            return Ok(());
        };
        // No other change takes hold of something meanwhile.
        let tx = db.transaction().await?;
        let sql = "SELECT generation FROM psyche_forge.repositories WHERE name=$1 FOR UPDATE";
        let id: uuid::Uuid = tx.query_one(sql, &[&repo]).await?.try_get(0)?;
        let objects = pointed(&self.root.join(id.to_string())).await?;
        let live: Result<Vec<_>> = objects.iter().map(Pointer::named).collect();
        large.catalog.keep(Large::holder(repo), &live?).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Bring the bytes that a person's folder has beside its commits. Hand the
    /// answer to [`Self::brought`] once the history points to them.
    pub(super) async fn bring(&self, repo: &str, from: &Path) -> Result<Vec<(Sha256, PathBuf)>> {
        let Some(large) = &self.large else {
            return Ok(Vec::new());
        };
        let beside = Beside::of(from)?;
        if beside.is_empty() {
            return Ok(Vec::new());
        }
        let find = |pointer: &Pointer| beside.find(pointer);
        let mut brought = large.bring(repo, from, find).await?;
        // Git LFS looks after its own.
        brought.retain(|(_, path)| beside.owns(path));
        Ok(brought)
    }

    /// Free the room of what a push brought. Bytes of a branch that was not
    /// pushed stay, as the store lets go of what no repository holds.
    pub(super) async fn brought(&self, repo: &str, brought: Vec<(Sha256, PathBuf)>) -> Result<()> {
        let (Some(large), false) = (&self.large, brought.is_empty()) else {
            return Ok(());
        };
        let held = large.catalog.held(Large::holder(repo)).await?;
        for (_, path) in brought.iter().filter(|(sha, _)| held.contains_key(sha)) {
            fs::remove_file(path)?;
        }
        Ok(())
    }

    /// Put the bytes in place of the pointers that a fresh checkout holds. Those
    /// of Git LFS go where its client finds them.
    pub(super) async fn fill(&self, repo: &str, work: &Path) -> Result<()> {
        let Some(large) = &self.large else {
            return Ok(());
        };
        let held = large.catalog.held(Large::holder(repo)).await?;
        let beside = Beside::of(work)?;
        let names = git(work, &["ls-files", "-z"], b"")?;
        for name in String::from_utf8(names).map_err(|_| invalid())?.split('\0') {
            let path = work.join(name);
            let Ok(about) = path.symlink_metadata() else {
                continue;
            };
            if name.is_empty() || !about.is_file() || about.len() > pointer::LONGEST {
                continue;
            }
            let Some(pointer) = Pointer::parse(&fs::read(&path)?) else {
                continue;
            };
            let lfs = pointer.stored().is_none();
            let to = if lfs { beside.lfs(&pointer) } else { path };
            if lfs && (!held.contains_key(&pointer.named()?) || to.exists()) {
                continue;
            }
            fs::create_dir_all(to.parent().ok_or_else(invalid)?)?;
            // The pointer stays until the bytes are complete.
            let partial = to.with_file_name(format!(".{}", uuid::Uuid::new_v4()));
            let mut file = tokio::fs::File::create_new(&partial).await?;
            if let Err(error) = large.read(&pointer, &mut file).await {
                fs::remove_file(partial)?;
                return Err(error);
            }
            fs::set_permissions(&partial, about.permissions())?;
            fs::rename(partial, to)?;
        }
        Ok(())
    }
}
