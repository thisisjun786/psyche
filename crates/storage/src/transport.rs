// SPDX-License-Identifier: AGPL-3.0-only
//! Move a job to another worker: its code, its large files and its session.
//!
//! [`pack`] stores the bytes in [`LargeFiles`] and returns the [`Parcel`] that
//! names them. [`carry`] copies what another store lacks. [`unpack`] checks
//! every byte again and puts the job into a new folder, all of it or nothing.
//! None of this decides who may have the job. The core does that first.
use crate::large_files::{Bucket, LargeFiles, LargeFilesError, Sha256, StoreError, UsingGuard};
use crate::recovery::forge::pointer::{Form, LONGEST, Pointer};
use crate::recovery::forge::snapshot;
use psys_contract::handoff::{Attachment, Blob, Notes, Parcel, ParcelLimits, Refusal};
use sha2::Digest as _;
use std::io;
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use tokio::fs::{self, File};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use uuid::Uuid;

const CHUNK: usize = 256 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error("{0} is not an ordinary file in its folder")]
    NotAFile(String),
    #[error("the store does not have {0}")]
    Missing(String),
    #[error("the content of {0} is damaged")]
    Damaged(String),
    #[error("{0} would replace a file of the code or lead through a link")]
    InTheWay(String),
    #[error("the destination already exists")]
    Occupied,
    #[error("the code cannot be packed or restored: {0}")]
    Code(#[from] snapshot::SnapshotError),
    #[error(transparent)]
    Store(#[from] LargeFilesError),
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl From<StoreError> for TransportError {
    fn from(error: StoreError) -> Self {
        match error {
            StoreError::Missing(sha256) => Self::Missing(sha256.to_string()),
            StoreError::Differs(sha256) => Self::Damaged(sha256.to_string()),
            StoreError::Store(error) => Self::Store(error),
        }
    }
}

type Result<T> = std::result::Result<T, TransportError>;

/// What to take along. Names are relative and use `/`.
#[derive(Clone, Copy, Debug)]
pub struct Contents<'a> {
    pub job: &'a str,
    pub notes: &'a Notes,
    /// The folder of the job. If it is a Git checkout, its branch and its
    /// uncommitted files travel as well, with the content of its Git LFS
    /// files. Ignored files, stashes and other branches do not.
    pub work: &'a Path,
    /// Files in `work` that travel apart from the code, such as a model or a
    /// data set. One that Git tracks is part of the code already.
    pub files: &'a [String],
    /// The folder of the saved session, and its files. Close the session or
    /// stop its writer first.
    pub session: Option<(&'a Path, &'a [String])>,
}

/// A stored parcel. Keep the guard until the parcel itself is recorded, so
/// that a cleanup of the store cannot take its files.
#[derive(Debug)]
pub struct Packed {
    pub parcel: Parcel,
    pub guard: UsingGuard,
}

/// Where the parts of a job ended up below the destination.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unpacked {
    pub work: PathBuf,
    pub session: PathBuf,
}

/// Store everything a job needs to go on elsewhere. The job's folder stays as
/// it is. Do not change it meanwhile.
///
/// # Errors
/// Fails if a file is missing, a link or over a limit, or the store fails.
pub async fn pack(
    store: &LargeFiles,
    contents: Contents<'_>,
    limits: &ParcelLimits,
) -> Result<Packed> {
    let scratch = Scratch::new(&std::env::temp_dir()).await?;
    let mut sources = Vec::new();
    for name in contents.files {
        inside(contents.work, name).await?;
    }
    let mut files = contents.files.to_vec();
    let (mut pointers, mut large) = (Vec::new(), Vec::new());
    let mut code = if contents.work.join(".git").exists() {
        let bundle = scratch.0.join("code.bundle");
        let (work, out) = (contents.work.to_owned(), bundle.clone());
        let apart = files.clone();
        let taken = blocking(move || snapshot::take(&work, &apart, &out)).await??;
        files.retain(|name| !taken.held.contains(name));
        large.clone_from(&taken.large);
        for (name, pointer) in &taken.pointers {
            // A checkout can hold the pointer instead of the content.
            if let Ok(path) = inside(contents.work, name).await
                && fs::metadata(&path).await?.len() == pointer.size
                && read_pointer(&path).await?.as_ref() != Some(pointer)
            {
                files.push(name.clone());
                pointers.push((name.clone(), pointer.clone()));
            }
        }
        let blob = measure(&bundle).await?;
        sources.push((bundle, blob.clone()));
        Some(taken.code(blob))
    } else {
        None
    };
    let mut attach = async |folder: &Path, names: &[String]| -> Result<Vec<Attachment>> {
        let mut attached = Vec::new();
        for name in names {
            let path = inside(folder, name).await?;
            let blob = measure(&path).await?;
            let mode = fs::metadata(&path).await?.permissions().mode();
            sources.push((path, blob.clone()));
            attached.push(Attachment {
                name: name.clone(),
                blob,
                executable: mode & 0o100 != 0,
            });
        }
        Ok(attached)
    };
    let files = attach(contents.work, &files).await?;
    for (name, pointer) in &pointers {
        let found = files.iter().find(|file| file.name == *name);
        if !found.is_some_and(|file| names(pointer, &file.blob)) {
            return Err(TransportError::Damaged(name.clone()));
        }
    }
    let session = match contents.session {
        Some((folder, names)) => attach(folder, names).await?,
        None => Vec::new(),
    };
    if let Some(code) = &mut code {
        for (path, pointer) in large {
            if files.iter().any(|file| names(&pointer, &file.blob)) {
                continue;
            }
            let blob = measure(&path).await?;
            if !names(&pointer, &blob) {
                return Err(TransportError::Damaged(pointer.sha256));
            }
            sources.push((path, blob.clone()));
            code.large.push(blob);
        }
    }
    let parcel = Parcel {
        job: contents.job.into(),
        notes: contents.notes.clone(),
        code,
        files,
        session,
    };
    parcel.check(limits)?;
    let guard = store.using_all(hashes(&parcel)?).await;
    for (path, blob) in sources {
        let sha256 = hash(&blob)?;
        if !store.holds(Bucket::Files, &sha256, blob.size).await? {
            let file = File::open(path).await?;
            store.store(Bucket::Files, &sha256, blob.size, file).await?;
        }
    }
    Ok(Packed { parcel, guard })
}

/// Copy what `to` lacks of a parcel. Repeating it after a break only sends
/// what is still missing. Keep the guard until the parcel is recorded there.
///
/// # Errors
/// Fails if the parcel is invalid, or content is missing or damaged.
pub async fn carry(
    parcel: &Parcel,
    from: &LargeFiles,
    to: &LargeFiles,
    limits: &ParcelLimits,
) -> Result<UsingGuard> {
    parcel.check(limits)?;
    let guard = to.using_all(hashes(parcel)?).await;
    for blob in parcel.blobs() {
        let sha256 = hash(blob)?;
        if !to.holds(Bucket::Files, &sha256, blob.size).await? {
            from.copy(Bucket::Files, &sha256, blob.size, to).await?;
        }
    }
    Ok(guard)
}

/// Restore a job into `dest`, which must not exist. It appears complete or not
/// at all. The code is in `work`, on its branch and with its uncommitted and
/// staged changes as such, and the session in `session`.
///
/// # Errors
/// Fails if the parcel is invalid, content is missing or damaged, or a file
/// does not fit beside the code. Nothing is left behind then.
pub async fn unpack(
    store: &LargeFiles,
    parcel: &Parcel,
    dest: &Path,
    limits: &ParcelLimits,
) -> Result<Unpacked> {
    parcel.check(limits)?;
    let dest = std::path::absolute(dest)?;
    if fs::symlink_metadata(&dest).await.is_ok() {
        return Err(TransportError::Occupied);
    }
    // On the same disk, so that the last step is one rename.
    let parent = dest.parent().ok_or(TransportError::Occupied)?;
    let scratch = Scratch::new(parent).await?;
    let stage = scratch.0.join("job");
    let (work, session) = (stage.join("work"), stage.join("session"));
    for folder in [&stage, &session] {
        private(folder).await?;
    }
    if let Some(code) = &parcel.code {
        let bundle = scratch.0.join("code.bundle");
        write(store, &code.bundle, &bundle, false).await?;
        let (code, to) = (code.clone(), work.clone());
        let large = code.large.clone();
        blocking(move || snapshot::restore(&bundle, &code, &to)).await??;
        for blob in &large {
            let object = object(&work, blob).await?;
            write(store, blob, &object, false).await?;
        }
    } else {
        private(&work).await?;
    }
    for (folder, attached) in [(&work, &parcel.files), (&session, &parcel.session)] {
        for file in attached {
            let pointer = match &parcel.code {
                Some(_) if folder == &work => pointed(folder, file).await?,
                _ => false,
            };
            let path = beside(folder, &file.name).await?;
            write(store, &file.blob, &path, file.executable).await?;
            if pointer {
                // Without it, Git LFS could not push what was not pushed yet.
                fs::copy(&path, object(&work, &file.blob).await?).await?;
            }
        }
    }
    let synced = stage.clone();
    blocking(move || sync(&synced)).await??;
    if fs::symlink_metadata(&dest).await.is_ok() {
        return Err(TransportError::Occupied);
    }
    fs::rename(&stage, &dest).await?;
    File::open(parent).await?.sync_all().await?;
    Ok(Unpacked {
        work: dest.join("work"),
        session: dest.join("session"),
    })
}

fn hash(blob: &Blob) -> Result<Sha256> {
    let parsed = blob.sha256.parse();
    parsed.map_err(|_| Refusal::Invalid("sha256").into())
}

fn hashes(parcel: &Parcel) -> Result<Vec<Sha256>> {
    parcel.blobs().map(hash).collect()
}

async fn measure(path: &Path) -> Result<Blob> {
    let mut file = File::open(path).await?;
    let (mut hasher, mut size) = (sha2::Sha256::new(), 0);
    let mut chunk = vec![0; CHUNK];
    loop {
        let read = file.read(&mut chunk).await?;
        if read == 0 {
            break;
        }
        hasher.update(&chunk[..read]);
        size += read as u64;
    }
    let sha256 = Sha256(hasher.finalize().into()).to_string();
    Ok(Blob { sha256, size })
}

/// The stored bytes under a new name, checked against their hash on the way.
async fn write(store: &LargeFiles, blob: &Blob, path: &Path, executable: bool) -> Result<()> {
    let sha256 = hash(blob)?;
    let mut options = File::options();
    options
        .write(true)
        .create_new(true)
        .mode(if executable { 0o700 } else { 0o600 });
    let mut file = options.open(path).await?;
    store
        .read_into(Bucket::Files, &sha256, blob.size, &mut file)
        .await?;
    file.flush().await?;
    Ok(())
}

fn names(pointer: &Pointer, blob: &Blob) -> bool {
    pointer.sha256 == blob.sha256 && pointer.size == blob.size
}

async fn read_pointer(path: &Path) -> io::Result<Option<Pointer>> {
    if fs::metadata(path).await?.len() > LONGEST {
        return Ok(None);
    }
    // A job carries Git LFS files. A pointer of our own travels as the text it is.
    Ok(Pointer::parse(&fs::read(path).await?).filter(|pointer| pointer.form == Form::Lfs))
}

/// Make room for a file that the code only points to. Nothing else in the code
/// gives way, and only for the very bytes that the pointer names.
async fn pointed(work: &Path, file: &Attachment) -> Result<bool> {
    let Ok(path) = inside(work, &file.name).await else {
        return Ok(false);
    };
    let pointer = read_pointer(&path).await?;
    let pointed = pointer.is_some_and(|pointer| names(&pointer, &file.blob));
    if pointed {
        fs::remove_file(&path).await?;
    }
    Ok(pointed)
}

/// The place of Git LFS for these bytes in a restored checkout.
async fn object(work: &Path, blob: &Blob) -> io::Result<PathBuf> {
    let pointer = Pointer {
        form: Form::Lfs,
        sha256: blob.sha256.clone(),
        size: blob.size,
    };
    let object = pointer.object(&work.join(".git/lfs/objects"));
    fs::create_dir_all(object.parent().unwrap_or(work)).await?;
    Ok(object)
}

/// An ordinary file that is reached without a link.
async fn inside(folder: &Path, name: &str) -> Result<PathBuf> {
    let refused = || TransportError::NotAFile(name.into());
    let mut path = folder.to_owned();
    let mut parts = name.split('/').peekable();
    while let Some(part) = parts.next() {
        if matches!(part, "" | "." | "..") {
            return Err(refused());
        }
        path.push(part);
        let kind = fs::symlink_metadata(&path).await.map_err(|_| refused())?;
        let expected = if parts.peek().is_some() {
            kind.is_dir()
        } else {
            kind.is_file()
        };
        if !expected {
            return Err(refused());
        }
    }
    Ok(path)
}

/// A new name below `folder`. The code can hold links, so look at each step.
async fn beside(folder: &Path, name: &str) -> Result<PathBuf> {
    let refused = || TransportError::InTheWay(name.into());
    let mut path = folder.to_owned();
    let mut parts = name.split('/').peekable();
    while let Some(part) = parts.next() {
        path.push(part);
        match fs::symlink_metadata(&path).await {
            Ok(found) if found.is_dir() && parts.peek().is_some() => {}
            Ok(_) => return Err(refused()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                if parts.peek().is_some() {
                    fs::create_dir(&path).await?;
                }
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(path)
}

fn sync(folder: &Path) -> io::Result<()> {
    for entry in std::fs::read_dir(folder)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            sync(&entry.path())?;
        } else if kind.is_file() {
            std::fs::File::open(entry.path())?.sync_all()?;
        }
    }
    std::fs::File::open(folder)?.sync_all()
}

async fn private(folder: &Path) -> io::Result<()> {
    let folder = folder.to_owned();
    blocking(move || std::fs::DirBuilder::new().mode(0o700).create(folder)).await?
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> io::Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(io::Error::other)
}

struct Scratch(PathBuf);

impl Scratch {
    async fn new(parent: &Path) -> io::Result<Self> {
        let path = parent.join(format!(".parcel-{}", Uuid::new_v4()));
        private(&path).await?;
        Ok(Self(path))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
