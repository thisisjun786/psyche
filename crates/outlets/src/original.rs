// SPDX-License-Identifier: AGPL-3.0-only
//! One name for an entry in any of the three stores of originals. What is made from an
//! original names it in `made_from`, and the same name leads back to it.
//!
//! ```
//! use psys_outlets::original::OriginalRef;
//!
//! let mail: OriginalRef = "ingest:12/3".parse().unwrap();
//! assert_eq!(mail, OriginalRef::Ingest { message: 12, version: 3 });
//! assert_eq!(OriginalRef::of(&mail.source()), Some(mail));
//! ```
use crate::{At, BoxFuture, Owner, commit::Unsure, outlets::SourceRef};
use psys_types::FileRef;
use std::{fmt, str::FromStr};

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum OriginalRef {
    /// One line of a conversation, as the session journal names it. A change raises `revision`.
    Session { line: String, revision: u64 },
    /// One version of a message that was read in.
    Ingest { message: i64, version: u32 },
    /// What was on a screen or heard. It never changes.
    Capture { id: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NoOriginal;

impl fmt::Display for NoOriginal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an original is named like line/..., ingest:12/3 or capture:ID")
    }
}

impl std::error::Error for NoOriginal {}

impl OriginalRef {
    /// The name of the store: `session`, `ingest` or `capture`.
    #[must_use]
    pub const fn store(&self) -> &'static str {
        match self {
            Self::Session { .. } => "session",
            Self::Ingest { .. } => "ingest",
            Self::Capture { .. } => "capture",
        }
    }

    /// The source to put into `made_from`.
    #[must_use]
    pub fn source(&self) -> SourceRef {
        let revision = match self {
            Self::Session { revision, .. } => *revision,
            // Each version has a name of its own, so that older ones stand as history.
            Self::Ingest { .. } | Self::Capture { .. } => 1,
        };
        SourceRef {
            id: self.to_string(),
            revision,
        }
    }

    /// The source that every version shares.
    #[must_use]
    pub fn root(&self) -> SourceRef {
        match self {
            Self::Ingest { message, .. } => SourceRef {
                id: format!("ingest:{message}"),
                revision: 1,
            },
            Self::Session { .. } | Self::Capture { .. } => self.source(),
        }
    }

    /// The original that a source names. `None` for a record, a document in Git or anything
    /// else that no store of originals holds.
    #[must_use]
    pub fn of(source: &SourceRef) -> Option<Self> {
        let named = source.id.parse().ok()?;
        Some(match named {
            Self::Session { line, .. } => Self::Session {
                line,
                revision: source.revision,
            },
            other => other,
        })
    }
}

impl fmt::Display for OriginalRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Session { line, .. } => write!(f, "line/{line}"),
            Self::Ingest { message, version } => write!(f, "ingest:{message}/{version}"),
            Self::Capture { id } => write!(f, "capture:{id}"),
        }
    }
}

/// The name alone. A line of a conversation is taken at its first revision.
impl FromStr for OriginalRef {
    type Err = NoOriginal;

    fn from_str(text: &str) -> Result<Self, NoOriginal> {
        let named = if let Some(line) = text.strip_prefix("line/") {
            Some(Self::Session {
                line: line.into(),
                revision: 1,
            })
        } else if let Some(id) = text.strip_prefix("capture:") {
            Some(Self::Capture { id: id.into() })
        } else {
            let place = text.strip_prefix("ingest:");
            let place = place.and_then(|place| place.split_once('/'));
            place.and_then(|(message, version)| {
                Some(Self::Ingest {
                    message: message.parse().ok()?,
                    version: version.parse().ok()?,
                })
            })
        };
        // One original has one name, so `ingest:012/3` is none.
        named
            .filter(|named| named.to_string() == text && !text.ends_with([':', '/']))
            .ok_or(NoOriginal)
    }
}

/// An original as its store holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Original {
    pub name: OriginalRef,
    /// When it was said, sent or seen.
    pub at: At,
    /// Who said it or where it was, such as a sender, an app or the address of a page.
    pub from: String,
    pub title: Option<String>,
    pub text: String,
    /// The source has removed it since. The words that stood there are in the version before.
    pub gone: bool,
    pub files: Vec<FileRef>,
}

/// Opens originals by their name, whichever store holds them. The core joins the stores.
pub trait Opens: Send + Sync {
    /// `None` if no store that is open holds it for this person.
    fn open<'a>(
        &'a self,
        owner: &'a Owner,
        name: &'a OriginalRef,
    ) -> BoxFuture<'a, Result<Option<Original>, Unsure>>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_leads_back_to_the_same_original_in_every_store() {
        let line = r#"{"agent":"mara","name":"a/b","person":"ann","product":"p"}/12/0"#;
        for (name, store) in [
            (
                OriginalRef::Session {
                    line: line.into(),
                    revision: 4,
                },
                "session",
            ),
            (
                OriginalRef::Ingest {
                    message: 12,
                    version: 3,
                },
                "ingest",
            ),
            (
                OriginalRef::Capture {
                    id: "mac/1:a".into(),
                },
                "capture",
            ),
        ] {
            assert_eq!(name.store(), store);
            assert_eq!(OriginalRef::of(&name.source()), Some(name));
        }
        let mail = |version| OriginalRef::Ingest {
            message: 12,
            version,
        };
        assert_eq!(mail(1).root(), mail(2).root());
        assert_ne!(mail(1).source(), mail(2).source());
    }

    #[test]
    fn what_no_store_holds_is_no_original() {
        for id in [
            "record:12",
            "git:research/a.md/1@c",
            "run/x/1",
            "ingest:12",
            "ingest:012/3",
            "ingest:+1/3",
            "ingest:x/1",
            "capture:",
            "line/",
            "",
        ] {
            let source = SourceRef {
                id: id.into(),
                revision: 1,
            };
            assert_eq!(OriginalRef::of(&source), None, "{id}");
        }
    }
}
