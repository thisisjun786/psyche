// SPDX-License-Identifier: AGPL-3.0-only
#![forbid(unsafe_code)]
#![doc = include_str!("../README.md")]

use psys_outlets::{
    BoxFuture,
    rows::{RowError, named, sha256},
};
use serde::{Deserialize, Serialize};

/// Where a message belongs. The provider's own names, as text.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Place {
    /// The name under which the channel is registered.
    pub channel: String,
    /// A chat, a room or a mail address.
    pub room: String,
    /// A thread or topic inside the room. An answer without it lands elsewhere.
    pub topic: Option<String>,
}

/// A reference to a file. The ledgers never hold its bytes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Attachment {
    pub name: String,
    pub media_type: String,
    /// What the channel or the product opens it by, such as a provider's file ID
    /// or the digest of a stored file.
    pub handle: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Author {
    /// The provider's ID, which the channel has checked. A shown name proves nothing.
    pub id: String,
    pub name: String,
    pub automated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Inbound {
    /// The same for every repeat of one message. Unique within its channel.
    pub id: String,
    pub place: Place,
    pub author: Author,
    pub text: String,
    pub attachments: Vec<Attachment>,
    pub reply_to: Option<String>,
    pub sent_ms: u64,
}

/// Words that stay with the product. A ledger holds only where they are and
/// what they were, so withdrawing the original leaves no copy behind.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Payload {
    /// What [`Payloads`] opens the words by.
    pub handle: String,
    /// SHA-256 of the words, in lowercase hexadecimal digits.
    pub sha256: String,
}

impl Payload {
    /// Refer to `text`, which the product keeps under `handle`.
    #[must_use]
    pub fn of(handle: impl Into<String>, text: &str) -> Self {
        Self {
            handle: handle.into(),
            sha256: sha256(text.as_bytes()),
        }
    }

    #[must_use]
    pub fn matches(&self, text: &str) -> bool {
        self.sha256 == sha256(text.as_bytes())
    }
}

/// The product's own store of words.
pub trait Payloads: Send + Sync {
    /// The words behind a handle. `None` once they were withdrawn, which cancels
    /// the delivery. Answer an error while nobody can tell.
    fn open<'a>(&'a self, handle: &'a str) -> BoxFuture<'a, Result<Option<String>, String>>;
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Outbound {
    pub place: Place,
    /// Empty in the ledger if there is a `payload`. A channel gets the words.
    pub text: String,
    pub attachments: Vec<Attachment>,
    pub reply_to: Option<String>,
    /// Ask for no sound where the channel can do that.
    pub silent: bool,
    /// One line above the message, for mail. The ledger holds it until the
    /// delivery ends, so it should say nothing that may be withdrawn.
    // Left out while unset. The digest of an earlier message has to stay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    /// Keep the words out of the ledger. Then `text` has to be empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<Payload>,
}

impl Outbound {
    #[must_use]
    pub fn text(place: Place, text: impl Into<String>) -> Self {
        Self {
            place,
            text: text.into(),
            attachments: Vec::new(),
            reply_to: None,
            silent: false,
            subject: None,
            payload: None,
        }
    }

    /// A message whose words stay with the product.
    #[must_use]
    pub fn referring(place: Place, payload: Payload) -> Self {
        Self {
            payload: Some(payload),
            ..Self::text(place, "")
        }
    }

    #[must_use]
    pub fn with_subject(mut self, subject: impl Into<String>) -> Self {
        self.subject = Some(subject.into());
        self
    }

    /// Whether a ledger can record this message.
    ///
    /// # Errors
    /// Names what contradicts itself.
    pub fn check(&self) -> Result<(), RowError> {
        if let Some(subject) = &self.subject
            && subject.contains(char::is_control)
        {
            return Err(RowError::Invalid("a subject is one line"));
        }
        if let Some(payload) = &self.payload {
            named(&payload.handle)?;
            let hex = |b: u8| matches!(b, b'0'..=b'9' | b'a'..=b'f');
            if payload.sha256.len() != 64 || !payload.sha256.bytes().all(hex) {
                return Err(RowError::Invalid("a payload needs its SHA-256"));
            }
            if !self.text.is_empty() {
                return Err(RowError::Invalid("a message has a text or a payload"));
            }
        }
        Ok(())
    }
}

/// Messages after a cursor, and the cursor after them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Batch {
    pub messages: Vec<Inbound>,
    pub cursor: Option<String>,
}

/// The outward half of a channel.
pub trait Sends: Send + Sync {
    fn name(&self) -> &str;
    /// Try once. Pass `id` on where the provider takes a key against duplicates.
    /// Answer [`Sent::Unknown`] unless it is certain what happened.
    fn send<'a>(&'a self, id: &'a str, message: &'a Outbound) -> BoxFuture<'a, Sent>;
    /// Find out whether an earlier attempt arrived. Many providers cannot tell,
    /// and then [`Found::Unknown`] is the right answer. The words of a payload
    /// that is gone are missing here.
    fn look_up<'a>(&'a self, id: &'a str, message: &'a Outbound) -> BoxFuture<'a, Found>;
}

/// The inward half of a channel.
pub trait Receives: Send + Sync {
    fn name(&self) -> &str;
    fn receive<'a>(&'a self, cursor: Option<&'a str>) -> BoxFuture<'a, Result<Batch, String>>;
}

/// The provider's proof that a message arrived.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    /// The provider's ID of the message.
    pub message: String,
    pub at_ms: u64,
}

/// The result of one attempt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Sent {
    Delivered(Receipt),
    /// It certainly did not arrive. `retry_after_ms` is `None` if trying again is useless.
    Refused {
        reason: String,
        retry_after_ms: Option<u64>,
    },
    /// The connection broke or the answer was unclear.
    Unknown {
        reason: String,
    },
}

/// What a look at the provider showed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Found {
    Delivered(Receipt),
    /// It certainly did not arrive, and no longer can.
    Absent,
    /// Something else stands there under this ID. The delivery ends, and nothing
    /// is sent over it.
    Altered,
    /// The provider cannot tell, or did not answer.
    Unknown,
}
