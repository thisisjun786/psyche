//! Mnemosyne stores blobs by SHA-256 in a local folder or an S3-compatible store that the host supplies. Psyche reads
//! and writes the folder itself. It moves the bytes of an external store only through presigned URLs.
//!
//! [`LargeFiles`] knows only bytes. [`catalog`] records in PostgreSQL who holds which of them, [`transfer`] gives out
//! signed addresses and [`input`] keeps copies near the jobs of a worker.

pub mod catalog;
pub mod input;
mod reading;
pub mod transfer;

pub use reading::Reading;

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::str::{self, FromStr};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use chrono::{DateTime, Utc};
use futures_util::{Stream, StreamExt as _, stream::BoxStream};
use hmac::{Hmac, KeyInit, Mac};
use regex::Regex;
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Deserializer};
use sha2::Digest as _;
use tokio::fs::{self, File};
use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::sync::{OwnedRwLockReadGuard, RwLock};
use url::Url;
use uuid::Uuid;

const ADDRESS_LIFE: Duration = Duration::from_secs(3600);
const PARTIAL: &str = "partial";
/// Most that one piece of a streamed file takes in memory.
pub const CHUNK: usize = 64 * 1024;
/// The largest object. S3 takes no more in one upload.
pub const LARGEST: u64 = 5 << 30;
const CALL_LIMIT: Duration = Duration::from_secs(30);
/// For the bytes of one object, which can be many gigabytes. A signed address lasts as long.
const TRANSFER_LIMIT: Duration = ADDRESS_LIFE;
static XML: LazyLock<[Regex; 5]> = LazyLock::new(|| {
    [
        r"(?s)<Contents>(.*?)</Contents>",
        r"(?s)<Key>(.*?)</Key>",
        r"<Size>(\d+)</Size>",
        r"<LastModified>(.*?)</LastModified>",
        r"(?s)<NextContinuationToken>(.*?)</NextContinuationToken>",
    ]
    .map(|pat| Regex::new(pat).unwrap())
});

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Sha256(pub [u8; 32]);

#[derive(Debug, thiserror::Error)]
#[error("a sha256 is 64 hex digits")]
pub struct NotSha256;

impl FromStr for Sha256 {
    type Err = NotSha256;

    fn from_str(text: &str) -> Result<Self, NotSha256> {
        // Check every byte since `u8::from_str_radix` accepts `+f`.
        if text.len() != 64 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(NotSha256);
        }
        let mut digest = [0; 32];
        for (byte, pair) in digest.iter_mut().zip(text.as_bytes().chunks(2)) {
            let pair = str::from_utf8(pair).map_err(|_| NotSha256)?;
            *byte = u8::from_str_radix(pair, 16).map_err(|_| NotSha256)?;
        }
        Ok(Self(digest))
    }
}

impl fmt::Display for Sha256 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&base16ct::lower::encode_string(&self.0))
    }
}

/// A short name for a key of several parts. Two different keys never share it.
#[must_use]
pub fn name_of(parts: &[&str]) -> String {
    let mut hash = sha2::Sha256::new();
    for part in parts {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part.as_bytes());
    }
    Sha256(hash.finalize().into()).to_string()
}

impl<'de> Deserialize<'de> for Sha256 {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // Owned because percent-decoded path segments or JSON strings with escapes cannot borrow.
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bucket {
    Files,
    Brain,
}

impl Bucket {
    pub fn folder(self) -> &'static str {
        match self {
            Self::Files => "files",
            Self::Brain => "brain",
        }
    }

    pub fn of_folder(name: &str) -> Option<Self> {
        [Self::Files, Self::Brain]
            .into_iter()
            .find(|bucket| bucket.folder() == name)
    }
}

#[derive(Clone, Debug)]
pub struct Address {
    endpoint: Url,
    bucket: String,
}

impl Address {
    pub fn parse(text: &str) -> Option<Self> {
        let mut endpoint = Url::parse(text).ok()?;
        let bucket = endpoint
            .path_segments()?
            .next_back()
            .filter(|b| !b.is_empty())?
            .to_owned();
        endpoint.path_segments_mut().ok()?.pop();
        Some(Self { endpoint, bucket })
    }

    #[must_use]
    pub fn is_http(&self) -> bool {
        matches!(self.endpoint.scheme(), "http" | "https")
    }

    fn name(&self, bucket: Bucket) -> String {
        match bucket {
            Bucket::Files => self.bucket.clone(),
            Bucket::Brain => format!("{}-brain", self.bucket),
        }
    }

    fn bucket(&self, bucket: Bucket) -> String {
        let base = self.endpoint.as_str().trim_end_matches('/');
        format!("{base}/{}", self.name(bucket))
    }

    fn object(&self, bucket: Bucket, key: &str) -> Url {
        Url::parse(&format!("{}/{}", self.bucket(bucket), encode(key)))
            .expect("an encoded key keeps the endpoint an address")
    }
}

struct Key {
    id: String,
    secret: String,
    region: String,
}

/// Holds the `gc_gate` read lock across [`LargeFiles::holds`] and DB recording so daily GC cannot delete a reused object.
#[derive(Debug)]
pub struct UsingGuard {
    _guard: OwnedRwLockReadGuard<()>,
}

struct S3 {
    address: Address,
    key: Key,
    client: Client,
}

pub struct BuiltIn {
    root: PathBuf,
    /// The objects whose hash was right when a part of them was asked for, as their
    /// files were then.
    whole: Mutex<HashMap<PathBuf, Stamp>>,
}

/// Shows that nobody has written to a file since.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp(u64, Option<SystemTime>, [i64; 4]);

impl Stamp {
    async fn of(file: &File) -> io::Result<Self> {
        let kept = file.metadata().await?;
        #[cfg(unix)]
        let more = {
            use std::os::unix::fs::MetadataExt as _;
            let place = [kept.dev().cast_signed(), kept.ino().cast_signed()];
            [place[0], place[1], kept.ctime(), kept.ctime_nsec()]
        };
        #[cfg(not(unix))]
        let more = [0; 4];
        Ok(Self(kept.len(), kept.modified().ok(), more))
    }
}

enum Backend {
    S3(Box<S3>),
    BuiltIn(BuiltIn),
}

pub struct LargeFiles {
    backend: Backend,
    gc_gate: Arc<RwLock<()>>,
    pinned: Arc<Mutex<HashSet<Sha256>>>,
}

#[derive(Debug)]
pub struct Upload {
    pub url: Url,
    pub headers: [(&'static str, String); 2],
}

#[derive(Debug, PartialEq, Eq)]
pub struct Object {
    pub key: String,
    pub size: u64,
    pub modified: i64,
}

#[derive(Debug, thiserror::Error)]
pub enum LargeFilesError {
    #[error("the large-file store could not be reached: {0}")]
    Unreachable(reqwest::Error),
    #[error("the large-file store answered {0}")]
    Status(StatusCode),
    #[error("the large-file store's answer does not parse: {0}")]
    Parse(&'static str),
    #[error("an object already exists at that sha256 with a different size")]
    SizeMismatch,
    #[error("the built-in large-file store's folder: {0}")]
    Folder(#[from] io::Error),
}

impl From<reqwest::Error> for LargeFilesError {
    fn from(error: reqwest::Error) -> Self {
        Self::Unreachable(error.without_url())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum TakeError {
    #[error("the sender stopped before the end")]
    Interrupted,
    #[error("the bytes are not the expected size and sha256")]
    Differs,
    #[error("a large file holds at most 5 GiB")]
    TooLarge,
    #[error(transparent)]
    Folder(#[from] io::Error),
    #[error(transparent)]
    Store(#[from] LargeFilesError),
}

/// Why bytes could not move in or out of a store under their sha256.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("the store does not have {0}")]
    Missing(Sha256),
    #[error("the bytes of {0} are not the expected size and sha256")]
    Differs(Sha256),
    #[error(transparent)]
    Store(#[from] LargeFilesError),
}

impl From<io::Error> for StoreError {
    fn from(error: io::Error) -> Self {
        Self::Store(error.into())
    }
}

/// `None` for a file that is gone.
fn there<T>(found: io::Result<T>) -> io::Result<Option<T>> {
    match found {
        Ok(found) => Ok(Some(found)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

type Bytes = BoxStream<'static, io::Result<Vec<u8>>>;

/// Bytes on their way into the store, without a name. Dropping it removes them.
struct Partial(PathBuf);

/// Write `bytes` to a new file in `folder` and sync it. At most `limit` bytes.
async fn spool<B: AsRef<[u8]>, E>(
    folder: &Path,
    limit: u64,
    bytes: &mut (impl Stream<Item = Result<B, E>> + Unpin),
) -> Result<(Partial, Sha256, u64), TakeError> {
    let partial = Partial(folder.join(Uuid::new_v4().to_string()));
    let mut options = File::options();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options.open(&partial.0).await?;
    let (mut hasher, mut written) = (sha2::Sha256::new(), 0);
    while let Some(chunk) = bytes.next().await {
        let chunk = chunk.map_err(|_| TakeError::Interrupted)?;
        let chunk = chunk.as_ref();
        written += chunk.len() as u64;
        if written > limit {
            return Err(TakeError::TooLarge);
        }
        hasher.update(chunk);
        file.write_all(chunk).await?;
    }
    // On disk before it has its name, so a crash cannot leave a short file under a sha256.
    file.sync_all().await?;
    Ok((partial, Sha256(hasher.finalize().into()), written))
}

impl Drop for Partial {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

impl LargeFiles {
    pub fn new(address: Address, region: &str, key_id: String, secret: String) -> Self {
        let client = crate::http_client::builder()
            .timeout(CALL_LIMIT)
            .build()
            .expect("a client with a time limit builds");
        Self::of(Backend::S3(Box::new(S3 {
            address,
            key: Key {
                id: key_id,
                secret,
                region: region.to_owned(),
            },
            client,
        })))
    }

    /// Writes nothing to `root` until the first upload, so a check reads a restored folder without changing it.
    pub fn built_in(root: PathBuf) -> Self {
        Self::of(Backend::BuiltIn(BuiltIn {
            root,
            whole: Mutex::default(),
        }))
    }

    fn of(backend: Backend) -> Self {
        Self {
            backend,
            gc_gate: Arc::new(RwLock::new(())),
            pinned: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    pub fn streamed(&self) -> Option<&BuiltIn> {
        match &self.backend {
            Backend::S3(_) => None,
            Backend::BuiltIn(built_in) => Some(built_in),
        }
    }

    /// Removes the uploads a stopped core left unfinished. `&mut self` is the proof that no upload is running.
    pub async fn clear_unfinished(&mut self) -> io::Result<()> {
        match &self.backend {
            Backend::S3(_) => Ok(()),
            Backend::BuiltIn(built_in) => built_in.clear_partial().await,
        }
    }

    /// Removes uploads that stopped longer than a day ago, also while others run. No transfer takes that long.
    pub async fn clear_abandoned(&self) -> io::Result<()> {
        const DAY: Duration = Duration::from_secs(24 * 3600);
        let Backend::BuiltIn(built_in) = &self.backend else {
            return Ok(());
        };
        let mut entries = match fs::read_dir(built_in.root.join(PARTIAL)).await {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            entries => entries?,
        };
        // One can get its name or be removed by another program after it was listed.
        while let Some(entry) = entries.next_entry().await? {
            let Some(upload) = there(entry.metadata().await)? else {
                continue;
            };
            let since = upload.modified()?.elapsed();
            if since.is_ok_and(|since| since > DAY) {
                there(fs::remove_file(entry.path()).await)?;
            }
        }
        Ok(())
    }

    fn lock_pinned(&self) -> std::sync::MutexGuard<'_, HashSet<Sha256>> {
        self.pinned.lock().expect("pinned hashes lock poisoned")
    }

    /// Pins `sha256` through recording its DB reference; acquires `gc_gate` first so an active `begin_gc` clears first.
    pub async fn using(&self, sha256: Sha256) -> UsingGuard {
        self.using_all([sha256]).await
    }

    /// Pins every hash of `shas` under one read lock. A caller needing several pins asks once: the gate is fair, so a
    /// second read lock taken while `begin_gc` waits for the first would wait for the pass that waits for the first.
    pub async fn using_all(&self, shas: impl IntoIterator<Item = Sha256>) -> UsingGuard {
        let guard = Arc::clone(&self.gc_gate).read_owned().await;
        self.lock_pinned().extend(shas);
        UsingGuard { _guard: guard }
    }

    pub async fn begin_gc(&self) {
        let _gate = self.gc_gate.write().await;
        self.lock_pinned().clear();
    }

    pub async fn delete_if_unpinned(
        &self,
        bucket: Bucket,
        key: &str,
    ) -> Result<bool, LargeFilesError> {
        let _gate = self.gc_gate.write().await;
        if key
            .parse::<Sha256>()
            .is_ok_and(|s| self.lock_pinned().contains(&s))
        {
            return Ok(false);
        }
        self.delete(bucket, key).await?;
        Ok(true)
    }

    /// A URL that reads the object from an external store. Read the built-in store through [`Self::streamed`].
    pub fn download(&self, bucket: Bucket, sha256: &Sha256) -> Option<Url> {
        match &self.backend {
            Backend::S3(s3) => {
                let url = s3.address.object(bucket, &sha256.to_string());
                Some(s3.sign("GET", url, &[]))
            }
            Backend::BuiltIn(_) => None,
        }
    }

    /// Where to send an object for an external store. Write to the built-in store through [`Self::streamed`].
    pub fn upload(&self, bucket: Bucket, sha256: &Sha256, content_type: &str) -> Option<Upload> {
        let Backend::S3(s3) = &self.backend else {
            return None;
        };
        let checksum = STANDARD.encode(sha256.0);
        let signed = [
            ("content-type", content_type),
            ("x-amz-checksum-sha256", &checksum),
        ];
        let obj = s3.address.object(bucket, &sha256.to_string());
        Some(Upload {
            url: s3.sign("PUT", obj, &signed),
            headers: signed.map(|(k, v)| (k, v.to_owned())),
        })
    }

    /// An external store vouches for the hash with its own checksum; the built-in store only ever keeps bytes it hashed itself.
    /// A caller records a reference to an object this reports as held, so the built-in store first puts its name on disk.
    pub async fn holds(
        &self,
        bucket: Bucket,
        sha256: &Sha256,
        size: u64,
    ) -> Result<bool, LargeFilesError> {
        match &self.backend {
            Backend::S3(s3) => s3.holds(bucket, sha256, size).await,
            Backend::BuiltIn(built_in) => match fs::metadata(built_in.object(bucket, sha256)).await
            {
                Ok(kept) if kept.len() == size => {
                    // The name can be newer than its folders' last sync: an upload not answered yet, one whose sync
                    // failed, or one a stopped core left.
                    built_in.lasting(bucket).await?;
                    Ok(true)
                }
                Ok(_) => Err(LargeFilesError::SizeMismatch),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
                Err(error) => Err(error.into()),
            },
        }
    }

    /// Put a file into either kind of store. The store checks its hash.
    pub async fn store(
        &self,
        bucket: Bucket,
        sha256: &Sha256,
        size: u64,
        file: File,
    ) -> Result<(), StoreError> {
        self.put(bucket, sha256, size, chunks(file)).await
    }

    /// Put bytes that are already in memory into either kind of store.
    ///
    /// # Errors
    /// The store does not answer, or the bytes have another hash.
    pub async fn store_bytes(
        &self,
        bucket: Bucket,
        sha256: &Sha256,
        bytes: &[u8],
    ) -> Result<(), StoreError> {
        let whole = bytes.to_vec();
        let once = futures_util::stream::once(async { Ok(whole) }).boxed();
        self.put(bucket, sha256, bytes.len() as u64, once).await
    }

    /// Copy an object straight into another store, which checks its hash.
    pub async fn copy(
        &self,
        bucket: Bucket,
        sha256: &Sha256,
        size: u64,
        to: &Self,
    ) -> Result<(), StoreError> {
        let bytes = self.get(bucket, sha256, size).await?;
        to.put(bucket, sha256, size, bytes).await
    }

    /// Copy every object that `to` lacks, such as after a restore into a folder next to an external store. Returns how
    /// many were copied.
    pub async fn copy_missing(&self, to: &Self) -> Result<usize, StoreError> {
        let mut copied = 0;
        for bucket in [Bucket::Files, Bucket::Brain] {
            for object in self.list(bucket).await? {
                let Ok(sha256) = object.key.parse() else {
                    continue;
                };
                if !to.holds(bucket, &sha256, object.size).await? {
                    self.copy(bucket, &sha256, object.size, to).await?;
                    copied += 1;
                }
            }
        }
        Ok(copied)
    }

    /// Write an object to `out` and check it. On an error `out` holds bytes
    /// that must not be used. A folder can change after an upload, so this does
    /// not rely on the name of the object.
    pub async fn read_into(
        &self,
        bucket: Bucket,
        sha256: &Sha256,
        size: u64,
        out: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), StoreError> {
        let mut reading = self.open(bucket, sha256, size).await?;
        while let Some(chunk) = reading.next().await? {
            out.write_all(&chunk).await?;
        }
        Ok(())
    }

    /// Read an object piece by piece. The last piece comes only once the whole matches its size and hash, so a reader
    /// that gets to the end has the exact bytes.
    pub async fn open(
        &self,
        bucket: Bucket,
        sha256: &Sha256,
        size: u64,
    ) -> Result<Reading, StoreError> {
        Ok(Reading::new(
            self.get(bucket, sha256, size).await?,
            *sha256,
            size,
        ))
    }

    /// Put bytes of unknown hash into either kind of store, and name them by what they turn out to be.
    pub async fn add<B: AsRef<[u8]>, E>(
        &self,
        bucket: Bucket,
        bytes: &mut (impl Stream<Item = Result<B, E>> + Unpin),
    ) -> Result<(Sha256, u64), TakeError> {
        match &self.backend {
            Backend::BuiltIn(built_in) => {
                let folder = built_in.partial().await?;
                let (partial, sha256, size) = spool(&folder, LARGEST, bytes).await?;
                built_in.publish(bucket, &sha256, partial).await?;
                Ok((sha256, size))
            }
            Backend::S3(_) => {
                // The signature of an upload names the hash, so the bytes wait on disk until it is known.
                let (partial, sha256, size) = spool(&std::env::temp_dir(), LARGEST, bytes).await?;
                let file = File::open(&partial.0).await?;
                match self.store(bucket, &sha256, size, file).await {
                    Ok(()) => Ok((sha256, size)),
                    Err(StoreError::Store(error)) => Err(error.into()),
                    Err(StoreError::Differs(_) | StoreError::Missing(_)) => Err(TakeError::Differs),
                }
            }
        }
    }

    async fn get(&self, bucket: Bucket, sha256: &Sha256, size: u64) -> Result<Bytes, StoreError> {
        match &self.backend {
            Backend::BuiltIn(built_in) => {
                let found = built_in.open(bucket, sha256).await?;
                let (file, kept) = found.ok_or(StoreError::Missing(*sha256))?;
                if kept != size {
                    return Err(StoreError::Differs(*sha256));
                }
                Ok(chunks(file))
            }
            Backend::S3(s3) => {
                let url = s3.sign("GET", s3.address.object(bucket, &sha256.to_string()), &[]);
                let request = s3.client.get(url).timeout(TRANSFER_LIMIT);
                let answer = request.send().await.map_err(LargeFilesError::from)?;
                match answer.status() {
                    StatusCode::OK if answer.content_length().is_some_and(|len| len != size) => {
                        Err(StoreError::Differs(*sha256))
                    }
                    StatusCode::OK => Ok(answer
                        .bytes_stream()
                        .map(|chunk| chunk.map(Into::into).map_err(io::Error::other))
                        .boxed()),
                    StatusCode::NOT_FOUND => Err(StoreError::Missing(*sha256)),
                    status => Err(LargeFilesError::Status(status).into()),
                }
            }
        }
    }

    async fn put(
        &self,
        bucket: Bucket,
        sha256: &Sha256,
        size: u64,
        mut bytes: Bytes,
    ) -> Result<(), StoreError> {
        match &self.backend {
            Backend::BuiltIn(built_in) => {
                match built_in.take(bucket, sha256, size, &mut bytes).await {
                    Ok(()) => Ok(()),
                    Err(TakeError::Folder(error)) => Err(error.into()),
                    Err(TakeError::Store(error)) => Err(error.into()),
                    Err(TakeError::Interrupted | TakeError::Differs | TakeError::TooLarge) => {
                        Err(StoreError::Differs(*sha256))
                    }
                }
            }
            Backend::S3(s3) => {
                let upload = self
                    .upload(bucket, sha256, "application/octet-stream")
                    .expect("an S3 store signs uploads");
                let mut request = s3
                    .client
                    .put(upload.url)
                    .timeout(TRANSFER_LIMIT)
                    // S3 refuses an upload of unknown length.
                    .header("content-length", size)
                    .body(reqwest::Body::wrap_stream(bytes));
                for (name, value) in upload.headers {
                    request = request.header(name, value);
                }
                let answer = request.send().await.map_err(LargeFilesError::from)?;
                match answer.status() {
                    status if status.is_success() => Ok(()),
                    // The checksum in the signature did not match the bytes.
                    StatusCode::BAD_REQUEST => Err(StoreError::Differs(*sha256)),
                    status => Err(LargeFilesError::Status(status).into()),
                }
            }
        }
    }

    pub async fn list(&self, bucket: Bucket) -> Result<Vec<Object>, LargeFilesError> {
        match &self.backend {
            Backend::S3(s3) => s3.list(bucket).await,
            Backend::BuiltIn(built_in) => Ok(built_in.list(bucket).await?),
        }
    }

    /// When an object last arrived, in seconds since 1970. `None` if it is not there or the store does not say.
    pub async fn modified(
        &self,
        bucket: Bucket,
        sha256: &Sha256,
    ) -> Result<Option<i64>, LargeFilesError> {
        match &self.backend {
            Backend::S3(s3) => s3.modified(bucket, sha256).await,
            Backend::BuiltIn(built_in) => match fs::metadata(built_in.object(bucket, sha256)).await
            {
                Ok(kept) => {
                    let since = kept.modified()?.duration_since(std::time::UNIX_EPOCH);
                    Ok(since.ok().map(|since| since.as_secs().cast_signed()))
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(error) => Err(error.into()),
            },
        }
    }

    pub async fn delete(&self, bucket: Bucket, key: &str) -> Result<(), LargeFilesError> {
        match &self.backend {
            Backend::S3(s3) => s3.delete(bucket, key).await,
            Backend::BuiltIn(built_in) => {
                let kept = built_in.root.join(bucket.folder()).join(key);
                match fs::remove_file(kept).await {
                    Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error.into()),
                    _ => Ok(()),
                }
            }
        }
    }
}

impl S3 {
    async fn modified(
        &self,
        bucket: Bucket,
        sha256: &Sha256,
    ) -> Result<Option<i64>, LargeFilesError> {
        let url = self.sign(
            "HEAD",
            self.address.object(bucket, &sha256.to_string()),
            &[],
        );
        let answer = self.client.head(url).send().await?;
        if answer.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let answer = answer.error_for_status()?;
        let modified = answer
            .headers()
            .get("last-modified")
            .and_then(|value| value.to_str().ok());
        let modified = modified.and_then(|text| chrono::DateTime::parse_from_rfc2822(text).ok());
        Ok(modified.map(|at| at.timestamp()))
    }

    async fn holds(
        &self,
        bucket: Bucket,
        sha256: &Sha256,
        size: u64,
    ) -> Result<bool, LargeFilesError> {
        const MODE: (&str, &str) = ("x-amz-checksum-mode", "ENABLED");
        let url = self.sign(
            "HEAD",
            self.address.object(bucket, &sha256.to_string()),
            &[MODE],
        );
        let answer = self.client.head(url).header(MODE.0, MODE.1).send().await?;
        match answer.status() {
            StatusCode::NOT_FOUND => Ok(false),
            StatusCode::OK => {
                let header = |name| answer.headers().get(name).and_then(|v| v.to_str().ok());
                // `Response::content_length` reads body length, which HEAD responses omit.
                let ok_sum =
                    header("x-amz-checksum-sha256") == Some(STANDARD.encode(sha256.0).as_str());
                let ok_size = header("content-length") == Some(size.to_string().as_str());
                if ok_sum && ok_size {
                    Ok(true)
                } else if !ok_size {
                    Err(LargeFilesError::SizeMismatch)
                } else {
                    Err(LargeFilesError::Parse(
                        "an existing object has a missing or mismatched x-amz-checksum-sha256",
                    ))
                }
            }
            status => Err(LargeFilesError::Status(status)),
        }
    }

    async fn list(&self, bucket: Bucket) -> Result<Vec<Object>, LargeFilesError> {
        let mut objects = Vec::new();
        let mut token: Option<String> = None;
        loop {
            let mut addr = format!("{}?list-type=2", self.address.bucket(bucket));
            if let Some(t) = &token {
                addr.push_str(&format!("&continuation-token={}", encode(t)));
            }
            let url = Url::parse(&addr).expect("an encoded query keeps the bucket an address");
            let answer = self.client.get(self.sign("GET", url, &[])).send().await?;
            if answer.status() != StatusCode::OK {
                return Err(LargeFilesError::Status(answer.status()));
            }
            let body = answer.text().await?;
            for contents in XML[0].captures_iter(&body) {
                objects.push(object(&contents[1])?);
            }
            match XML[4].captures(&body) {
                Some(next) => token = Some(next[1].to_owned()),
                None => return Ok(objects),
            }
        }
    }

    async fn delete(&self, bucket: Bucket, key: &str) -> Result<(), LargeFilesError> {
        let url = self.sign("DELETE", self.address.object(bucket, key), &[]);
        let answer = self.client.delete(url).send().await?;
        if answer.status().is_success() {
            Ok(())
        } else {
            Err(LargeFilesError::Status(answer.status()))
        }
    }

    fn sign(&self, method: &str, url: Url, headers: &[(&str, &str)]) -> Url {
        presign(method, url, headers, &self.key, now())
    }
}

impl BuiltIn {
    /// The folder that holds a folder for each [`Bucket`].
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn object(&self, bucket: Bucket, sha256: &Sha256) -> PathBuf {
        self.root.join(bucket.folder()).join(sha256.to_string())
    }

    pub async fn open(&self, bucket: Bucket, sha256: &Sha256) -> io::Result<Option<(File, u64)>> {
        let file = match File::open(self.object(bucket, sha256)).await {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let size = file.metadata().await?.len();
        Ok(Some((file, size)))
    }

    /// Whether an open object has its size and hash, for a reader that takes only a
    /// part. The whole is read once, and again after someone wrote to the file.
    /// Leaves `file` at its start.
    async fn is_whole(
        &self,
        bucket: Bucket,
        sha256: &Sha256,
        size: u64,
        file: &mut File,
    ) -> io::Result<bool> {
        let name = self.object(bucket, sha256);
        let stamp = Stamp::of(file).await?;
        let known = || self.whole.lock().unwrap_or_else(PoisonError::into_inner);
        if known().get(&name) == Some(&stamp) {
            return Ok(true);
        }
        let mut reading = Reading::new(chunks(file.try_clone().await?), *sha256, size);
        let right = loop {
            match reading.next().await {
                Ok(Some(_)) => {}
                Ok(None) => break true,
                Err(StoreError::Store(LargeFilesError::Folder(error))) => return Err(error),
                Err(_) => break false,
            }
        };
        file.rewind().await?;
        if right && Stamp::of(file).await? == stamp {
            known().insert(name, stamp);
        }
        Ok(right)
    }

    pub async fn take<B: AsRef<[u8]>, E>(
        &self,
        bucket: Bucket,
        sha256: &Sha256,
        size: u64,
        bytes: &mut (impl Stream<Item = Result<B, E>> + Unpin),
    ) -> Result<(), TakeError> {
        let folder = self.partial().await?;
        let (partial, found, written) = match spool(&folder, size, bytes).await {
            Err(TakeError::TooLarge) => return Err(TakeError::Differs),
            result => result?,
        };
        if written != size || found != *sha256 {
            return Err(TakeError::Differs);
        }
        Ok(self.publish(bucket, sha256, partial).await?)
    }

    async fn partial(&self) -> io::Result<PathBuf> {
        let folder = self.root.join(PARTIAL);
        fs::create_dir_all(&folder).await?;
        Ok(folder)
    }

    /// Give synced bytes the name that they were checked against.
    async fn publish(&self, bucket: Bucket, sha256: &Sha256, partial: Partial) -> io::Result<()> {
        fs::create_dir_all(self.root.join(bucket.folder())).await?;
        fs::rename(&partial.0, self.object(bucket, sha256)).await?;
        self.lasting(bucket).await
    }

    /// Puts the names in `bucket` on disk. A power loss keeps a name, and a folder made for it, only once the folder
    /// that holds each is on disk: the bucket, the store, and the home the store is in. An upload is answered, and an
    /// object is reported as held, only after this. A name this fails for stays where it is, because a reference may
    /// already point at that object; it is held once a later sync succeeds.
    async fn lasting(&self, bucket: Bucket) -> io::Result<()> {
        for folder in self.root.join(bucket.folder()).ancestors().take(3) {
            File::open(folder).await?.sync_all().await?;
        }
        Ok(())
    }

    async fn clear_partial(&self) -> io::Result<()> {
        match fs::remove_dir_all(self.root.join(PARTIAL)).await {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }

    async fn list(&self, bucket: Bucket) -> io::Result<Vec<Object>> {
        let mut entries = match fs::read_dir(self.root.join(bucket.folder())).await {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        let mut objects = Vec::new();
        while let Some(entry) = entries.next_entry().await? {
            // Another program can remove it after it was listed.
            let Some(kept) = there(entry.metadata().await)? else {
                continue;
            };
            let modified = kept
                .modified()?
                .duration_since(UNIX_EPOCH)
                .map_or(0, |since| since.as_secs().cast_signed());
            objects.push(Object {
                key: entry.file_name().to_string_lossy().into_owned(),
                size: kept.len(),
                modified,
            });
        }
        Ok(objects)
    }
}

/// The pieces of a file, such as for [`catalog::Catalog::add`].
pub fn chunks(file: File) -> BoxStream<'static, io::Result<Vec<u8>>> {
    futures_util::stream::try_unfold(file, |mut file| async {
        let mut chunk = vec![0; CHUNK];
        let read = file.read(&mut chunk).await?;
        chunk.truncate(read);
        Ok((read > 0).then_some((chunk, file)))
    })
    .boxed()
}

fn object(contents: &str) -> Result<Object, LargeFilesError> {
    let field = |idx: usize, name| {
        XML[idx]
            .captures(contents)
            .map(|m| m[1].to_owned())
            .ok_or(LargeFilesError::Parse(name))
    };
    let modified = field(3, "an object has no LastModified")?;
    Ok(Object {
        key: field(1, "an object has no Key")?,
        size: field(2, "an object has no Size")?
            .parse()
            .map_err(|_| LargeFilesError::Parse("an object's Size is out of range"))?,
        modified: DateTime::parse_from_rfc3339(&modified)
            .map_err(|_| LargeFilesError::Parse("an object's LastModified is not a time"))?
            .timestamp(),
    })
}

fn now() -> DateTime<Utc> {
    DateTime::<Utc>::from(SystemTime::now())
}
fn encode(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                char::from(b).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn hmac(key: &[u8], data: &str) -> Vec<u8> {
    let mut mac =
        Hmac::<sha2::Sha256>::new_from_slice(key).expect("HMAC takes a key of any length");
    mac.update(data.as_bytes());
    mac.finalize().into_bytes().to_vec()
}

/// SigV4 query presigner for S3 (`UNSIGNED-PAYLOAD`). `url` must already be S3-encoded.
fn presign(
    method: &str,
    mut url: Url,
    headers: &[(&str, &str)],
    key: &Key,
    now: DateTime<Utc>,
) -> Url {
    let (date, time) = (
        now.format("%Y%m%d").to_string(),
        now.format("%Y%m%dT%H%M%SZ").to_string(),
    );
    let scope = format!("{date}/{}/s3/aws4_request", key.region);
    // `Url::port` is None for the scheme's default port, matching the Host header.
    let raw_host = url.host_str().unwrap_or_default();
    let host = url
        .port()
        .map_or_else(|| raw_host.to_owned(), |p| format!("{raw_host}:{p}"));
    let mut signed: Vec<(String, String)> = headers
        .iter()
        .map(|(k, v)| {
            (
                k.to_ascii_lowercase(),
                v.split_whitespace().collect::<Vec<_>>().join(" "),
            )
        })
        .chain([("host".to_owned(), host)])
        .collect();
    signed.sort();
    let names = signed
        .iter()
        .map(|(k, _)| k.as_str())
        .collect::<Vec<_>>()
        .join(";");
    let hdrs: String = signed.iter().map(|(k, v)| format!("{k}:{v}\n")).collect();
    let cred = encode(&format!("{}/{scope}", key.id));
    let auth = format!(
        "X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential={cred}&X-Amz-Date={time}&X-Amz-Expires={}&X-Amz-SignedHeaders={}",
        ADDRESS_LIFE.as_secs(),
        encode(&names),
    );
    let query = match url.query().filter(|q| !q.is_empty()) {
        Some(q) => format!("{q}&{auth}"),
        None => auth,
    };
    let mut pairs: Vec<_> = query
        .split('&')
        .map(|p| p.split_once('=').unwrap_or((p, "")))
        .collect();
    pairs.sort_unstable();
    let cq = pairs
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&");
    let req = format!(
        "{method}\n{}\n{cq}\n{hdrs}\n{names}\nUNSIGNED-PAYLOAD",
        url.path()
    );
    let to_sign = format!(
        "AWS4-HMAC-SHA256\n{time}\n{scope}\n{}",
        base16ct::lower::encode_string(&sha2::Sha256::digest(req.as_bytes()))
    );
    let sk = [date.as_str(), &key.region, "s3", "aws4_request"]
        .iter()
        .fold(format!("AWS4{}", key.secret).into_bytes(), |k, part| {
            hmac(&k, part)
        });
    let sig = base16ct::lower::encode_string(&hmac(&sk, &to_sign));
    url.set_query(Some(&format!("{query}&X-Amz-Signature={sig}")));
    url
}

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use super::*;

    const SHA: &str = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";
    const SHA_1: &str = "0000000000000000000000000000000000000000000000000000000000000001";
    const SHA_2: &str = "0000000000000000000000000000000000000000000000000000000000000002";
    const CHECKSUM: &str = "n4bQgYhMfWWaL+qgxVrQFaO/TxsrC4Is0V1sFbDwCgg=";

    // The published AWS example ID used by the Botocore fixtures below.
    const EXAMPLE_ID: &str = concat!("AKIA", "IOSFODNN7EXAMPLE");

    fn key(region: &str) -> Key {
        Key { id: EXAMPLE_ID.into(), secret: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into(), region: region.into() }
    }

    type Vector = (&'static str, &'static [(&'static str, &'static str)], &'static str, &'static str);

    /// Botocore 1.44.18 signing vectors.
    const VECTORS: &[Vector] = &[
        ("PUT", &[("content-type", "video/mp4"), ("x-amz-checksum-sha256", CHECKSUM)], "us-east-1",
         "http://127.0.0.1:9000/files/9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential={id}%2F20261203%2Fus-east-1%2Fs3%2Faws4_request&X-Amz-Date=20261203T040506Z&X-Amz-Expires=3600&X-Amz-SignedHeaders=content-type%3Bhost%3Bx-amz-checksum-sha256&X-Amz-Signature=62f6dbd5388010718858be5ee877a5b5e4f67e5bbebc075e42a8f54c2458cc0b"),
        ("PUT", &[("content-type", "text/csv; charset=utf-8"), ("x-amz-checksum-sha256", CHECKSUM)], "us-east-1",
         "http://127.0.0.1:9000/files/9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential={id}%2F20261203%2Fus-east-1%2Fs3%2Faws4_request&X-Amz-Date=20261203T040506Z&X-Amz-Expires=3600&X-Amz-SignedHeaders=content-type%3Bhost%3Bx-amz-checksum-sha256&X-Amz-Signature=248001cfcd9a508e95bbbbfe817788909259797c27b50e3298d8d318b0a52a80"),
        ("GET", &[], "us-east-1",
         "http://127.0.0.1:9000/files/9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential={id}%2F20261203%2Fus-east-1%2Fs3%2Faws4_request&X-Amz-Date=20261203T040506Z&X-Amz-Expires=3600&X-Amz-SignedHeaders=host&X-Amz-Signature=46173cfaaac53fa266f8418e822ea2ebacb8cc18df5ca0806a616e12c4b098ca"),
        ("HEAD", &[("x-amz-checksum-mode", "ENABLED")], "eu-west-1",
         "https://store.example.com/files-brain/9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential={id}%2F20261203%2Feu-west-1%2Fs3%2Faws4_request&X-Amz-Date=20261203T040506Z&X-Amz-Expires=3600&X-Amz-SignedHeaders=host%3Bx-amz-checksum-mode&X-Amz-Signature=0139d6c9a04a5813179ef913864607d721094cba6c0b804c1ee7c0928c3b0c61"),
        ("GET", &[], "us-east-1",
         "https://store.example.com/files?list-type=2&continuation-token=a%2Fb%2Bc%3D%20d&X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential={id}%2F20261203%2Fus-east-1%2Fs3%2Faws4_request&X-Amz-Date=20261203T040506Z&X-Amz-Expires=3600&X-Amz-SignedHeaders=host&X-Amz-Signature=a40f19ff9f4e791391c035c74101c07b13f201a1ee871866790834135ad89ff6"),
        ("DELETE", &[], "us-east-1",
         "https://store.example.com/prefix/files/odd%20key%2Bname?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential={id}%2F20261203%2Fus-east-1%2Fs3%2Faws4_request&X-Amz-Date=20261203T040506Z&X-Amz-Expires=3600&X-Amz-SignedHeaders=host&X-Amz-Signature=725a5ecd01a7ff4447180af978d6abe4e0e7606110ee19cd863faad30dba9d9d"),
    ];

    #[test]
    fn presign_matches_botocore() {
        let now = DateTime::parse_from_rfc3339("2026-12-03T04:05:06Z").unwrap().with_timezone(&Utc);
        for &(method, headers, region, signed) in VECTORS {
            let signed = signed.replace("{id}", EXAMPLE_ID);
            let (unsigned, _) = signed.split_once("X-Amz-Algorithm").unwrap();
            let unsigned = Url::parse(&unsigned[..unsigned.len() - 1]).unwrap();
            assert_eq!(presign(method, unsigned, headers, &key(region), now).as_str(), signed, "{method}");
        }
    }

    async fn spawn_store(router: axum::Router) -> Arc<LargeFiles> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/files", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router).await });
        Arc::new(LargeFiles::new(Address::parse(&base).unwrap(), "us-east-1", "id".into(), "secret".into()))
    }

    #[tokio::test]
    async fn holds_returns_size_mismatch_when_existing_object_has_different_length() {
        use axum::{Router, extract::Path, http::HeaderMap, response::IntoResponse, routing::head};
        let (sha, other, no_sum): (Sha256, Sha256, Sha256) = (SHA.parse().unwrap(), SHA_1.parse().unwrap(), SHA_2.parse().unwrap());
        let router = Router::new().route("/files/{key}", head(move |Path(key): Path<String>| async move {
            if key != SHA && key != SHA_2 { return StatusCode::NOT_FOUND.into_response(); }
            let mut headers = HeaderMap::new();
            headers.insert("content-length", "123".parse().unwrap());
            if key == SHA { headers.insert("x-amz-checksum-sha256", CHECKSUM.parse().unwrap()); }
            (StatusCode::OK, headers).into_response()
        }));
        let lf = spawn_store(router).await;
        assert!(lf.holds(Bucket::Files, &sha, 123).await.unwrap());
        assert!(!lf.holds(Bucket::Files, &other, 123).await.unwrap());
        assert!(matches!(lf.holds(Bucket::Files, &sha, 456).await, Err(LargeFilesError::SizeMismatch)));
        assert!(matches!(lf.holds(Bucket::Files, &no_sum, 456).await, Err(LargeFilesError::SizeMismatch)));
    }

    #[tokio::test]
    async fn using_pins_hash_and_blocks_delete_if_unpinned_until_next_begin_gc() {
        use axum::{Router, extract::{Path, State}, routing::delete};
        let deleted = Arc::new(Mutex::new(Vec::<String>::new()));
        let router = Router::new()
            .route("/files/{key}", delete(|State(del): State<Arc<Mutex<Vec<String>>>>, Path(key): Path<String>| async move {
                del.lock().unwrap().push(key); StatusCode::NO_CONTENT
            }))
            .with_state(Arc::clone(&deleted));
        let lf = spawn_store(router).await;
        let (sha_a, sha_b): (Sha256, Sha256) = (SHA.parse().unwrap(), SHA_1.parse().unwrap());
        let (key_a, key_b) = (sha_a.to_string(), sha_b.to_string());

        lf.begin_gc().await;
        drop(lf.using(sha_a).await);
        assert!(!lf.delete_if_unpinned(Bucket::Files, &key_a).await.unwrap() && deleted.lock().unwrap().is_empty());

        let guard_b = lf.using(sha_b).await;
        let lf2 = Arc::clone(&lf);
        let waiter = tokio::spawn(async move { lf2.delete_if_unpinned(Bucket::Files, &key_b).await });
        tokio::task::yield_now().await;
        assert!(!waiter.is_finished() && deleted.lock().unwrap().is_empty());
        drop(guard_b);
        assert!(!waiter.await.unwrap().unwrap() && deleted.lock().unwrap().is_empty());

        lf.begin_gc().await;
        assert!(lf.delete_if_unpinned(Bucket::Files, &key_a).await.unwrap());
        assert_eq!(deleted.lock().unwrap().as_slice(), &[SHA.to_owned()]);
    }

    #[tokio::test]
    async fn using_all_pins_every_hash_under_one_lock_so_a_waiting_pass_starts_when_it_drops() {
        let lf = spawn_store(axum::Router::new()).await;
        let (a, b): (Sha256, Sha256) = (SHA.parse().unwrap(), SHA_1.parse().unwrap());
        lf.begin_gc().await;
        let guard = lf.using_all([a, b]).await;
        let pass = Arc::clone(&lf);
        let pass = tokio::spawn(async move { pass.begin_gc().await });
        tokio::task::yield_now().await;
        assert!(!pass.is_finished(), "the pass waits for the pins");
        drop(guard);
        tokio::time::timeout(Duration::from_secs(10), pass).await.expect("one drop lets the pass start").unwrap();
        assert!(lf.lock_pinned().is_empty(), "the pass clears the pins");
    }

    #[tokio::test]
    async fn using_all_keeps_each_of_its_hashes_from_a_delete_until_the_next_pass() {
        let lf = spawn_store(axum::Router::new()).await;
        let (a, b): (Sha256, Sha256) = (SHA.parse().unwrap(), SHA_1.parse().unwrap());
        lf.begin_gc().await;
        drop(lf.using_all([a, b]).await);
        for sha in [a, b] {
            assert!(!lf.delete_if_unpinned(Bucket::Files, &sha.to_string()).await.unwrap());
        }
    }

    struct Kept(LargeFiles, PathBuf);

    impl Kept {
        fn new(name: &str) -> Self {
            let home = std::env::temp_dir().join(format!("psyche-large-files-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&home);
            std::fs::create_dir_all(&home).unwrap();
            let root = home.join("large-files");
            Self(LargeFiles::built_in(root.clone()), root)
        }
        fn home(&self) -> &std::path::Path { self.1.parent().unwrap() }
        /// A folder that cannot be opened cannot be synced; the folders in it still take files.
        fn home_opens(&self, opens: bool) {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = if opens { 0o700 } else { 0o300 };
            std::fs::set_permissions(self.home(), std::fs::Permissions::from_mode(mode)).unwrap();
        }
        fn store(&self) -> &BuiltIn { self.0.streamed().unwrap() }
        fn names(&self, folder: &str) -> Vec<String> {
            std::fs::read_dir(self.1.join(folder)).into_iter().flatten().map(|e| e.unwrap().file_name().into_string().unwrap()).collect()
        }
    }

    impl Drop for Kept {
        fn drop(&mut self) {
            self.home_opens(true);
            let _ = std::fs::remove_dir_all(self.home());
        }
    }

    fn sha_of(bytes: &[u8]) -> Sha256 { Sha256(sha2::Sha256::digest(bytes).into()) }

    type Chunk = Result<&'static [u8], ()>;

    async fn take(kept: &Kept, sha256: &Sha256, size: u64, chunks: Vec<Chunk>) -> Result<(), TakeError> {
        kept.store().take(Bucket::Files, sha256, size, &mut futures_util::stream::iter(chunks)).await
    }

    #[tokio::test]
    async fn the_built_in_store_keeps_only_the_named_bytes() {
        let kept = Kept::new("take");
        let (film, sha) = (&b"a film in two parts"[..], sha_of(b"a film in two parts"));
        let size = film.len() as u64;
        let nothing = |kept: &Kept| assert_eq!((kept.names("files"), kept.names("partial")), (Vec::<String>::new(), vec![]));
        assert!(!kept.0.holds(Bucket::Files, &sha, size).await.unwrap());

        for other in [vec![Ok(&b"a film in two parts"[..18]), Ok(&b"!"[..])], vec![Ok(&film[..10])], vec![Ok(film), Ok(&b"!"[..])]] {
            assert!(matches!(take(&kept, &sha, size, other).await, Err(TakeError::Differs)));
            nothing(&kept);
        }
        assert!(matches!(take(&kept, &sha, size, vec![Ok(&film[..10]), Err(())]).await, Err(TakeError::Interrupted)));
        nothing(&kept);
        assert!(!kept.0.holds(Bucket::Files, &sha, size).await.unwrap());

        take(&kept, &sha, size, vec![Ok(&film[..10]), Ok(&film[10..])]).await.unwrap();
        assert_eq!((kept.names("files"), kept.names("partial")), (vec![sha.to_string()], vec![]));
        assert!(kept.0.holds(Bucket::Files, &sha, size).await.unwrap());
        assert!(!kept.0.holds(Bucket::Brain, &sha, size).await.unwrap());
        assert!(matches!(kept.0.holds(Bucket::Files, &sha, size + 1).await, Err(LargeFilesError::SizeMismatch)));
        let listed = kept.0.list(Bucket::Files).await.unwrap();
        assert_eq!(listed.iter().map(|o| (o.key.as_str(), o.size)).collect::<Vec<_>>(), [(sha.to_string().as_str(), size)]);
        assert!(listed[0].modified > 0 && kept.0.list(Bucket::Brain).await.unwrap().is_empty());
        let (_, held) = kept.store().open(Bucket::Files, &sha).await.unwrap().unwrap();
        assert!(held == size && kept.store().open(Bucket::Brain, &sha).await.unwrap().is_none());

        kept.0.delete(Bucket::Files, &sha.to_string()).await.unwrap();
        kept.0.delete(Bucket::Files, &sha.to_string()).await.unwrap();
        assert!(!kept.0.holds(Bucket::Files, &sha, size).await.unwrap());
    }

    #[tokio::test]
    async fn a_start_removes_the_unfinished_uploads_a_stopped_core_left() {
        let mut kept = Kept::new("partial");
        kept.0.clear_unfinished().await.unwrap();
        std::fs::create_dir_all(kept.1.join("partial")).unwrap();
        std::fs::write(kept.1.join("partial/left"), b"half a film").unwrap();
        let (film, sha) = (&b"a whole film"[..], sha_of(b"a whole film"));
        take(&kept, &sha, 12, vec![Ok(film)]).await.unwrap();
        kept.0.clear_unfinished().await.unwrap();
        assert_eq!((kept.names("files"), kept.names("partial")), (vec![sha.to_string()], vec![]));
    }

    #[tokio::test]
    async fn an_object_is_answered_for_and_held_only_once_its_name_is_on_disk() {
        let kept = Kept::new("unsynced");
        let (film, sha) = (&b"a film to keep"[..], sha_of(b"a film to keep"));
        let size = film.len() as u64;
        let refused = async || matches!(take(&kept, &sha, size, vec![Ok(film)]).await, Err(TakeError::Folder(_)));
        let held = async || kept.0.holds(Bucket::Files, &sha, size).await;
        let left = || (kept.names("files"), kept.names("partial"));

        kept.home_opens(false);
        assert!(refused().await, "the store's folders are new and the home that names them is not synced");
        assert_eq!(left(), (vec![sha.to_string()], vec![]), "the bytes have their name");
        assert!(matches!(held().await, Err(LargeFilesError::Folder(_))), "and no reference may be recorded to it");

        kept.home_opens(true);
        assert!(held().await.unwrap(), "a name left by an upload that was not answered is held once it is on disk");
        take(&kept, &sha, size, vec![Ok(film)]).await.unwrap();

        kept.home_opens(false);
        assert!(refused().await, "the same bytes again are not answered for either");
        assert!(held().await.is_err());
        kept.home_opens(true);
        assert!(held().await.unwrap(), "the object the first upload was answered for stays");
        assert_eq!(left(), (vec![sha.to_string()], vec![]));
    }
}
