// SPDX-License-Identifier: AGPL-3.0-only
//! Files too large for the history. A worktree commits a pointer in their place
//! and keeps the bytes beside it until a push brings them to the large-file store.
use super::{
    Error, Forge, Result, command, git, invalid,
    pointer::{self, Pointer},
};
use crate::large_files::{
    LARGEST, Sha256, StoreError,
    catalog::{About, Catalog, Holder, Kind},
};
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::io::AsyncWriteExt as _;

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
    fn holder(repo: &str) -> Holder<'_> {
        // A repository belongs to the installation, as the catalog of the Forge does.
        Holder {
            kind: Kind::Forge,
            owner: "",
            id: repo,
        }
    }

    /// Bring the staged bytes of a worktree to the store and record that `repo`
    /// needs every object its history points to.
    pub async fn hold(&self, repo: &str, dir: &Path, staged: &Staged) -> Result<()> {
        let objects = pointed(dir)?;
        let store = self.catalog.files();
        for (sha256, size) in &objects {
            if let Some(path) = staged.find(sha256) {
                let file = tokio::fs::File::open(path).await?;
                store
                    .store(crate::large_files::Bucket::Files, sha256, *size, file)
                    .await
                    .map_err(mismatch)?;
            }
        }
        let about = About::default();
        let held = self.catalog.record(Self::holder(repo), about, &objects);
        Ok(held.await?)
    }

    /// Let go of what the published history no longer points to.
    pub async fn settle(&self, repo: &str, dir: &Path) -> Result<()> {
        let live: Vec<_> = pointed(dir)?
            .into_iter()
            .map(|(sha256, _)| sha256)
            .collect();
        self.catalog.keep(Self::holder(repo), &live).await?;
        Ok(())
    }

    /// The bytes behind a pointer, from the store.
    pub async fn read(&self, pointer: &Pointer, out: &mut tokio::fs::File) -> Result<()> {
        let (sha256, size) = pointer.stored().ok_or_else(invalid)?;
        let files = self.catalog.files();
        files
            .read_into(crate::large_files::Bucket::Files, &sha256, size, out)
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

/// Every object of our own that any blob of this repository points to.
fn pointed(dir: &Path) -> Result<Vec<(Sha256, u64)>> {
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
    Ok(found.iter().filter_map(Pointer::stored).collect())
}

/// The bytes of large files that a worktree wrote and has not pushed.
pub(super) struct Staged(pub PathBuf);

impl Staged {
    fn find(&self, sha256: &Sha256) -> Option<PathBuf> {
        let path = self.0.join(sha256.to_string());
        path.is_file().then_some(path)
    }

    pub fn open(&self, pointer: &Pointer) -> io::Result<Option<fs::File>> {
        let found = pointer.stored().and_then(|(sha256, _)| self.find(&sha256));
        found.map(fs::File::open).transpose()
    }

    /// Copy the bytes in, piece by piece, and name them by their hash.
    pub fn add(&self, mut bytes: impl Read) -> Result<Pointer> {
        use sha2::Digest as _;
        fs::create_dir_all(&self.0)?;
        let partial = self.0.join("partial");
        let mut file = fs::File::create(&partial)?;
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
        fs::rename(partial, self.0.join(sha256.to_string()))?;
        Ok(Pointer::own(&sha256, size))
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

    /// Put the bytes in place of the pointers that a fresh checkout holds.
    pub(super) async fn fill(&self, work: &Path) -> Result<()> {
        let Some(large) = &self.large else {
            return Ok(());
        };
        let names = git(work, &["ls-files", "-z"], b"")?;
        for name in String::from_utf8(names).map_err(|_| invalid())?.split('\0') {
            let path = work.join(name);
            let Ok(about) = path.symlink_metadata() else {
                continue;
            };
            if name.is_empty() || !about.is_file() || about.len() > pointer::LONGEST {
                continue;
            }
            let found = Pointer::parse(&fs::read(&path)?);
            let Some(pointer) = found.filter(|pointer| pointer.stored().is_some()) else {
                continue;
            };
            // The pointer stays until the bytes are complete.
            let partial = path.with_file_name(format!(".{}", uuid::Uuid::new_v4()));
            let mut file = tokio::fs::File::create_new(&partial).await?;
            if let Err(error) = large.read(&pointer, &mut file).await {
                fs::remove_file(partial)?;
                return Err(error);
            }
            fs::set_permissions(&partial, about.permissions())?;
            fs::rename(partial, path)?;
        }
        Ok(())
    }
}
