// SPDX-License-Identifier: AGPL-3.0-only
//! Everything another worker needs to go on with a job, named by content.
//!
//! A parcel moves one job between workers of the same hub. It adds the code,
//! the large files and the saved session to the same [`Notes`] that a request
//! carries. It holds hashes, not bytes: `psys-storage` moves and checks those.
//! Unlike a [`Request`](super::Request) to another app, a parcel includes the
//! session, so never send one to another app.
use super::{Notes, Refusal, bundle};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Bytes named by their hash.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Blob {
    /// 64 lowercase hex digits.
    pub sha256: String,
    pub size: u64,
}

/// A Git bundle with the job's branch and what was not committed yet.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Code {
    pub bundle: Blob,
    /// `None` if the job worked on a detached commit.
    pub branch: Option<String>,
    pub head: String,
    /// A commit on top of `head` that holds the uncommitted files. A second
    /// parent holds what was staged, if anything was.
    pub uncommitted: Option<String>,
    /// Where the history of a shallow clone stops.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shallow: Vec<String>,
    /// Git LFS content that the code points to and no file of the parcel holds.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub large: Vec<Blob>,
}

/// A file to put back. Its name is relative to the folder it came from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Attachment {
    pub name: String,
    pub blob: Blob,
    #[serde(default)]
    pub executable: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Parcel {
    /// The job. A parcel with the same ID replaces an earlier one.
    pub job: String,
    pub notes: Notes,
    pub code: Option<Code>,
    /// Large files that Git does not hold, relative to the work folder.
    pub files: Vec<Attachment>,
    /// The saved session, relative to its own folder.
    pub session: Vec<Attachment>,
}

/// The most one parcel may bring.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ParcelLimits {
    pub files: usize,
    pub file_bytes: u64,
    pub total_bytes: u64,
}

impl Default for ParcelLimits {
    fn default() -> Self {
        Self {
            files: 10_000,
            file_bytes: 32 << 30,
            total_bytes: 128 << 30,
        }
    }
}

impl Parcel {
    /// Everything it names, in order. The same content can appear twice.
    pub fn blobs(&self) -> impl Iterator<Item = &Blob> {
        let files = self.files.iter().chain(&self.session).map(|a| &a.blob);
        let code = self.code.iter();
        code.flat_map(|code| std::iter::once(&code.bundle).chain(&code.large))
            .chain(files)
    }

    /// Check a parcel before using any part of it, on both ends.
    ///
    /// # Errors
    /// Fails if a name could leave its folder or repeats, a hash or commit is
    /// malformed, or the parcel is over a limit.
    pub fn check(&self, limits: &ParcelLimits) -> Result<(), Refusal> {
        if self.job.trim().is_empty() {
            return Err(Refusal::Invalid("job"));
        }
        self.notes.check()?;
        if let Some(code) = &self.code {
            let commits = std::iter::once(&code.head)
                .chain(&code.uncommitted)
                .chain(&code.shallow);
            if !commits.into_iter().all(|id| hex(id, &[40, 64])) {
                return Err(Refusal::Invalid("commit"));
            }
            if code.branch.as_deref().is_some_and(|b| !branch(b)) {
                return Err(Refusal::Invalid("branch"));
            }
        }
        for (part, attached) in [("file name", &self.files), ("session file", &self.session)] {
            // Some file systems treat names that differ only in case as one.
            let mut seen = BTreeSet::new();
            if !attached
                .iter()
                .all(|a| bundle::inside(&a.name) && seen.insert(a.name.to_lowercase()))
            {
                return Err(Refusal::Invalid(part));
            }
            // Git decides what its own folder holds.
            if attached.iter().any(|a| {
                a.name
                    .split('/')
                    .any(|part| part.eq_ignore_ascii_case(".git"))
            }) {
                return Err(Refusal::Invalid(part));
            }
        }
        let mut total = 0u64;
        for blob in self.blobs() {
            if !hex(&blob.sha256, &[64]) {
                return Err(Refusal::Invalid("sha256"));
            }
            total = total.saturating_add(blob.size);
            if blob.size > limits.file_bytes || total > limits.total_bytes {
                return Err(Refusal::ParcelTooLarge);
            }
        }
        let large = self.code.as_ref().map_or(0, |code| code.large.len());
        if self.files.len() + self.session.len() + large > limits.files {
            return Err(Refusal::ParcelTooLarge);
        }
        Ok(())
    }
}

fn hex(text: &str, lengths: &[usize]) -> bool {
    lengths.contains(&text.len()) && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Git checks the full rules. This only keeps a name from being an option or
/// another kind of ref.
fn branch(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('-') && bundle::inside(name)
}
