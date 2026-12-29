//! A host supplies the files it has already authorized. No skill controls
//! which paths the host opens. Resources are addressed by exact manifest key.

use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader, Cursor, Read};
use std::sync::Arc;

use serde_norway::Value;
use sha2::{Digest, Sha256};
use unicode_normalization::UnicodeNormalization;

use crate::harness::Bundled;
use crate::{Error, Hash};

/// The entire prompt-facing index entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Summary {
    pub name: String,
    pub description: String,
}

/// Bytes already owned by the host or a lazy read from its versioned store.
/// The expected SHA-256 comes from the host manifest, never from skill text.
pub struct Asset(Source);

type Open = dyn Fn() -> io::Result<Box<dyn Read>> + Send + Sync;

enum Source {
    Builtin(&'static [u8]),
    Bytes(Vec<u8>),
    Deferred(Hash, Box<Open>),
}

impl From<Vec<u8>> for Asset {
    fn from(bytes: Vec<u8>) -> Self {
        Self(Source::Bytes(bytes))
    }
}

impl Asset {
    pub fn deferred(
        hash: Hash,
        open: impl Fn() -> io::Result<Box<dyn Read>> + Send + Sync + 'static,
    ) -> Self {
        Self(Source::Deferred(hash, Box::new(open)))
    }

    fn open(&self) -> io::Result<Box<dyn Read + '_>> {
        match &self.0 {
            Source::Builtin(bytes) => Ok(Box::new(Cursor::new(bytes))),
            Source::Bytes(bytes) => Ok(Box::new(Cursor::new(bytes))),
            Source::Deferred(_, open) => open(),
        }
    }

    fn hash(&self) -> Hash {
        match &self.0 {
            Source::Builtin(bytes) => Sha256::digest(bytes).into(),
            Source::Bytes(bytes) => Sha256::digest(bytes).into(),
            Source::Deferred(hash, _) => *hash,
        }
    }

    fn read(&self) -> Result<Vec<u8>, Error> {
        let mut bytes = Vec::new();
        self.open()?.read_to_end(&mut bytes)?;
        if let Source::Deferred(expected, _) = &self.0
            && Hash::from(Sha256::digest(&bytes)) != *expected
        {
            return Err(Error::Changed);
        }
        Ok(bytes)
    }
}

/// One directory, with the document location kept out of the summary.
pub struct Package {
    pub(crate) summary: Summary,
    pub(crate) folder: String,
    pub(crate) document: &'static str,
    pub(crate) preferred_uppercase: bool,
    files: BTreeMap<String, Asset>,
}

impl Package {
    pub(crate) fn builtin(name: &str, bytes: &'static [u8]) -> Self {
        let files = [("SKILL.md".into(), Asset(Source::Builtin(bytes)))].into();
        Self::index(name, files).expect("bundled skill must have valid front matter")
    }

    // This private path accepts only a release selected by the host from
    // the on_request list. It never publishes the package to a catalog.
    pub(crate) fn requested(skill: &Bundled) -> Result<Draft, Error> {
        let (summary, _) = header(Cursor::new(skill.page), true)?;
        if summary.name != skill.name {
            return Err(Error::Invalid("skill name"));
        }
        let files = [("SKILL.md", skill.page)];
        let files = files.iter().chain(skill.files);
        let package = Self {
            summary,
            folder: skill.name.into(),
            document: "SKILL.md",
            preferred_uppercase: false,
            files: files
                .map(|(path, bytes)| ((*path).into(), Asset(Source::Builtin(bytes))))
                .collect(),
        };
        Arc::new(package).read_draft(true)
    }

    /// Select the filename before resolving conflicts between different sources.
    pub fn index(folder: &str, mut files: BTreeMap<String, Asset>) -> Result<Self, Error> {
        if files.keys().any(|path| !valid_path(path)) {
            return Err(Error::Invalid("file path"));
        }
        let document = if files.contains_key("SKILL.md") {
            "SKILL.md"
        } else {
            "skill.md"
        };
        let preferred_uppercase = document == "SKILL.md" && files.remove("skill.md").is_some();
        let file = files
            .get(document)
            .ok_or(Error::Invalid("missing SKILL.md"))?;
        // Do not read ahead into the procedure, even for a short document.
        let (summary, _) = header(BufReader::with_capacity(1, file.open()?), false)?;
        if normalize(folder) != summary.name {
            return Err(Error::Invalid("folder name"));
        }
        Ok(Self {
            summary,
            folder: folder.into(),
            document,
            preferred_uppercase,
            files,
        })
    }

    /// Explicit review selects this candidate, but cannot publish it. Freeze
    /// a private copy so subsequent edits never change the tested bytes.
    pub fn draft(mut self) -> Result<Draft, Error> {
        for asset in self.files.values_mut() {
            if matches!(asset.0, Source::Deferred(..)) {
                *asset = Asset::from(asset.read()?);
            }
        }
        Arc::new(self).load()
    }

    pub(crate) fn load(self: Arc<Self>) -> Result<Draft, Error> {
        self.read_draft(false)
    }

    fn read_draft(self: Arc<Self>, requested: bool) -> Result<Draft, Error> {
        let mut page = self.files[self.document].read()?;
        let (summary, offset) = header(Cursor::new(&page), requested)?;
        if summary != self.summary {
            return Err(Error::Changed);
        }
        page.drain(..offset);
        let body = String::from_utf8(page).map_err(|_| Error::Invalid("body encoding"))?;
        if body.trim().is_empty() {
            return Err(Error::Invalid("empty procedure"));
        }
        // Sorted relative names, length-framed, each followed by a fixed-width
        // digest. A script-only change also invalidates a test receipt.
        let mut hash = Sha256::new();
        for (path, asset) in &self.files {
            hash.update((path.len() as u64).to_be_bytes());
            hash.update(path.as_bytes());
            hash.update(asset.hash());
        }
        Ok(Draft {
            package: self,
            body,
            hash: hash.finalize().into(),
        })
    }

    pub(crate) fn copy_files(&self) -> Result<BTreeMap<String, Vec<u8>>, Error> {
        self.files
            .iter()
            .map(|(path, asset)| Ok((path.clone(), asset.read()?)))
            .collect()
    }
}

/// An inspected revision the host can test. Only the library can select a
/// published revision for a run.
pub struct Draft {
    pub(crate) package: Arc<Package>,
    body: String,
    hash: Hash,
}

impl Draft {
    pub fn summary(&self) -> &Summary {
        &self.package.summary
    }

    pub fn body(&self) -> &str {
        &self.body
    }

    pub fn hash(&self) -> Hash {
        self.hash
    }

    pub fn resource(&self, path: &str) -> Result<Vec<u8>, Error> {
        if path == self.package.document {
            return Err(Error::Missing);
        }
        self.package.files.get(path).ok_or(Error::Missing)?.read()
    }
}

pub(crate) fn normalize(name: &str) -> String {
    name.trim().nfkc().collect()
}

fn valid_path(path: &str) -> bool {
    !path.contains(['\\', ':'])
        && !path.chars().any(char::is_control)
        && path.split('/').all(|part| !matches!(part, "" | "." | ".."))
}

fn header(reader: impl BufRead, requested: bool) -> Result<(Summary, usize), Error> {
    // Bound malformed or unterminated headers independently of the body.
    let mut reader = reader.take(64 * 1024);
    let mut yaml = String::new();
    let start = reader.read_line(&mut yaml)?;
    if yaml.trim_end_matches(['\n', '\r']) != "---" {
        return Err(Error::Invalid("front matter"));
    }
    let end = loop {
        let pos = yaml.len();
        if reader.read_line(&mut yaml)? == 0 || reader.limit() == 0 {
            return Err(Error::Invalid("unterminated front matter"));
        }
        if yaml[pos..].trim_end_matches(['\n', '\r']) == "---" {
            break pos;
        }
    };
    let metadata: Value =
        serde_norway::from_str(&yaml[start..end]).map_err(|_| Error::Invalid("front matter"))?;
    let field = |key: &'static str| metadata[key].as_str().ok_or(Error::Invalid(key));
    let name = normalize(field("name")?);
    if !(1..=64).contains(&name.chars().count())
        || name.starts_with('-')
        || name.ends_with('-')
        || name.contains("--")
        || !name
            .chars()
            .all(|c| c == '-' || (c.is_alphanumeric() && !c.is_uppercase()))
    {
        return Err(Error::Invalid("name"));
    }
    let description = field("description")?;
    if description.trim().is_empty() || description.chars().count() > 1024 {
        return Err(Error::Invalid("description"));
    }
    if metadata.get("compatibility").is_some() {
        let text = field("compatibility")?;
        if text.trim().is_empty() || text.chars().count() > 500 {
            return Err(Error::Invalid("compatibility"));
        }
    }
    for key in ["license", "allowed-tools"] {
        if metadata.get(key).is_some() {
            field(key)?;
        }
    }
    if let Some(extra) = metadata.get("metadata") {
        let fields = extra.as_mapping().ok_or(Error::Invalid("metadata"))?;
        if fields
            .iter()
            .any(|(key, value)| !key.is_string() || !value.is_string())
        {
            return Err(Error::Invalid("metadata"));
        }
    }
    if let Some(disabled) = metadata.get("disable-model-invocation")
        && disabled.as_bool() != Some(false)
        && !(requested && disabled.as_bool() == Some(true))
    {
        return Err(Error::Invalid("disabled for model invocation"));
    }
    Ok((
        Summary {
            name,
            description: description.trim().into(),
        },
        yaml.len(),
    ))
}
