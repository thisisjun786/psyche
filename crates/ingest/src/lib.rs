// SPDX-License-Identifier: AGPL-3.0-only
#![forbid(unsafe_code)]
#![doc = include_str!("../README.md")]

mod maildir;
mod program;
pub use maildir::Maildir;
pub use program::Program;
mod store;
pub use store::{
    Arrival, Kept, MAX_ID, MessageId, Originals, Page, Query, Room, RoomNames, State,
    StoredContent, StoredFile, Taken, Version,
};

use serde::Deserialize;
use std::{future::Future, path::PathBuf, pin::Pin};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// Another round for this account was faster. Read again from its cursor.
    #[error("another round moved this account on")]
    Moved,
    #[error("{0}")]
    Invalid(&'static str),
    /// The round may or may not be kept. Read again from the cursor.
    #[error("the store did not confirm: {0}")]
    Unsure(String),
    /// Nothing of the round was kept.
    #[error("a file could not be kept: {0}")]
    File(String),
    #[error(transparent)]
    Connector(#[from] psys_connector_runner::Error),
}

/// One mailbox or one sign-in to a messenger.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Account {
    /// The kind of source, such as `discord` or `mail`.
    pub connector: String,
    /// The account there, in the words of the source.
    pub id: String,
}

/// From the first millisecond up to, but without, the second one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub from_ms: u64,
    pub to_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Sender {
    pub id: String,
    pub name: Option<String>,
}

/// A file that came with a message.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct File {
    pub name: String,
    pub media_type: String,
    /// Where the reader put the bytes. Without it the message says that there was
    /// a file, and a later round can still bring it.
    pub path: Option<PathBuf>,
}

/// One message as it stands at the source.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Message {
    pub room: String,
    /// Unique within the room.
    pub id: String,
    pub sent_ms: u64,
    /// When the source last changed it. A source that dates its edits sends this for
    /// every message, and `sent_ms` for one that was never edited. Otherwise leave
    /// it out, and a difference counts as the newest state.
    pub revised_ms: Option<u64>,
    pub sender: Sender,
    pub text: String,
    pub reply_to: Option<String>,
    #[serde(default)]
    pub files: Vec<File>,
    /// The message exactly as the source sent it. A difference in here alone makes
    /// no new version.
    pub raw: Option<String>,
}

/// What a reader saw. There is no event that sends.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Event {
    /// A room and the name that people see.
    Room { room: String, name: String },
    /// A new message, an edited one, or one that was seen before.
    Message(Message),
    /// It is gone at the source. Every version that was read stays.
    Deleted {
        room: String,
        id: String,
        /// Leave it out if the source does not say when.
        at_ms: Option<u64>,
    },
    /// Everything that the source has of this room from this time was read, also
    /// if that was nothing. What no reader covers counts as unread.
    Covered {
        room: String,
        from_ms: u64,
        to_ms: u64,
    },
}

/// Where a reader goes on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ask {
    /// What the reader last returned. `None` on the first round.
    pub cursor: Option<String>,
    /// Rooms that are left out. The store drops what comes from them in any case.
    pub excluded: Vec<String>,
}

/// What one round read, in the order it happened.
#[derive(Debug, Default)]
pub struct Read {
    pub events: Vec<Event>,
    /// Where the next round goes on.
    pub cursor: Option<String>,
    /// There is more to read right away.
    pub more: bool,
    /// Holds the files of the events until the store has them.
    pub scratch: Option<tempfile::TempDir>,
}

/// Reads one account. It can only return what it saw, so an account connected for
/// reading has no way to answer.
pub trait Reader: Send + Sync {
    fn account(&self) -> &Account;
    fn read<'a>(&'a self, ask: &'a Ask) -> BoxFuture<'a, Result<Read, Error>>;
}

/// What one round came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Round {
    pub taken: Taken,
    /// Call again right away.
    pub more: bool,
}

/// Read one round of an account and keep it together with its cursor. A round that
/// fails moves nothing, so the next one reads the same again. `now_ms` dates the
/// changes that the source does not.
///
/// # Errors
/// What the reader or the store reports.
pub async fn collect(
    reader: &dyn Reader,
    store: &dyn Originals,
    now_ms: u64,
) -> Result<Round, Error> {
    let account = reader.account();
    let ask = Ask {
        cursor: store.cursor(account).await?,
        excluded: store.excluded(account).await?,
    };
    let read = reader.read(&ask).await?;
    let taken = store.take(account, &ask, &read, now_ms).await?;
    Ok(Round {
        taken,
        more: read.more,
    })
}
