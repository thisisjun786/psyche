// SPDX-License-Identifier: AGPL-3.0-only
//! The port of the store of originals. `psys-ingest-pg` keeps it in PostgreSQL.
use crate::{Account, Ask, BoxFuture, Error, Read, Sender, Span};
use std::{fmt, str::FromStr};

/// The longest ID of an account, a room, a message or a connector, in bytes.
pub const MAX_ID: usize = 800;

/// A room of an account: a chat, a group or a mail folder.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Room {
    pub account: Account,
    pub id: String,
}

/// The ID of each room with the name that people see.
pub type RoomNames = Vec<(String, Option<String>)>;

/// The number of a message in the store. Written `ingest:12`, it is the address
/// that a memory names in `made_from`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct MessageId(pub i64);

impl fmt::Display for MessageId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ingest:{}", self.0)
    }
}

impl FromStr for MessageId {
    type Err = Error;
    fn from_str(text: &str) -> Result<Self, Error> {
        let number = text.strip_prefix("ingest:").and_then(|n| n.parse().ok());
        number.map(Self).ok_or(Error::Invalid(
            "an address of a read message looks like ingest:12",
        ))
    }
}

/// What a round changed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Taken {
    /// Versions that were added: new messages, edits and deletions.
    pub added: u64,
    /// Messages and deletions that said nothing new.
    pub same: u64,
    /// Messages and deletions in rooms that are left out.
    pub excluded: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredFile {
    pub name: String,
    pub media_type: String,
    /// The SHA-256 and the size in the store for large files. `None` if no reader
    /// brought the bytes.
    pub stored: Option<(String, u64)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredContent {
    pub sender: Sender,
    pub text: String,
    pub reply_to: Option<String>,
    pub files: Vec<StoredFile>,
    pub raw: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    Present(StoredContent),
    Deleted,
}

/// One state that a message had at the source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
    /// Counts up in the order in which the store learned of them.
    pub number: u32,
    /// Since when it stood like this at the source.
    pub at_ms: u64,
    /// When it was read.
    pub read_ms: u64,
    pub state: State,
}

/// A message with its latest version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Kept {
    pub id: MessageId,
    /// Its ID at the source.
    pub message: String,
    pub sent_ms: u64,
    pub latest: Version,
}

/// A message that is new, changed or gone since a reader last asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Arrival {
    /// Counts up in the order in which the store learned of it.
    pub number: u64,
    pub room: Room,
    /// The name of the room that people see.
    pub room_name: Option<String>,
    pub kept: Kept,
}

/// Messages sent within `span`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Query {
    pub room: Room,
    pub span: Span,
    /// `sent_ms` and `id` of the last message of the previous page.
    pub after: Option<(u64, MessageId)>,
    /// From the latest message back, in place of the oldest on.
    pub newest_first: bool,
    pub limit: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page {
    pub messages: Vec<Kept>,
    pub more: bool,
    /// Parts of the span that nobody read. Without them an empty page means that
    /// nothing was said.
    pub unread: Vec<Span>,
    /// The room is left out now.
    pub excluded: bool,
}

/// The originals of one person. What belongs to another is never returned.
pub trait Originals: Send + Sync {
    /// # Errors
    /// The store did not answer. The same holds for every other read.
    fn cursor<'a>(&'a self, account: &'a Account) -> BoxFuture<'a, Result<Option<String>, Error>>;

    /// Keep everything or nothing, and move the cursor from that of `ask` on.
    ///
    /// # Errors
    /// [`Error::Moved`] if the cursor is not that of `ask` any more. Also if a room
    /// was let back in while its files were left out. Read the round again.
    fn take<'a>(
        &'a self,
        account: &'a Account,
        ask: &'a Ask,
        read: &'a Read,
        now_ms: u64,
    ) -> BoxFuture<'a, Result<Taken, Error>>;

    /// Leave a room out from now on, or take it in again. It can be unknown so far.
    /// What was kept stays.
    fn exclude<'a>(&'a self, room: &'a Room, excluded: bool) -> BoxFuture<'a, Result<(), Error>>;

    fn excluded<'a>(&'a self, account: &'a Account) -> BoxFuture<'a, Result<Vec<String>, Error>>;

    /// Every account that was read.
    fn accounts(&self) -> BoxFuture<'_, Result<Vec<Account>, Error>>;

    /// Every room that was seen, with its name.
    fn rooms<'a>(&'a self, account: &'a Account) -> BoxFuture<'a, Result<RoomNames, Error>>;

    /// The stretches of time that were read, in order.
    fn coverage<'a>(&'a self, room: &'a Room) -> BoxFuture<'a, Result<Vec<Span>, Error>>;

    fn read<'a>(&'a self, query: &'a Query) -> BoxFuture<'a, Result<Page, Error>>;

    /// Every version, in the order of the source. The last one is the latest. Empty
    /// for a message that is not there.
    fn history(&self, message: MessageId) -> BoxFuture<'_, Result<Vec<Version>, Error>>;

    /// The messages whose latest version arrived after this number, oldest first. A
    /// version that another one replaced meanwhile is left out. Empty at the end.
    fn arrived(&self, after: u64, limit: u32) -> BoxFuture<'_, Result<Vec<Arrival>, Error>>;

    /// Delete messages with all their versions. Returns how many there were.
    fn delete<'a>(&'a self, messages: &'a [MessageId]) -> BoxFuture<'a, Result<u64, Error>>;
}
