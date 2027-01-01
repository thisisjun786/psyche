// SPDX-License-Identifier: AGPL-3.0-only
//! Rows that the clock, the deliveries, the messages and the approvals of a
//! product share with the store that keeps them.
//!
//! A part says what its rows mean and a store keeps them. Neither needs the
//! other's code, only this contract.
use crate::{At, BoxFuture, delivery::Attempts};
use serde::{Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::fmt;

/// Why a store or a row helper did nothing. Only [`RowError::Unsure`] leaves that open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowError {
    /// Another writer was faster. Read again and repeat.
    Conflict,
    /// The change may or may not be saved. Read again before acting.
    Unsure(String),
    /// The saved row with this key cannot be read.
    Damaged(String),
    Invalid(&'static str),
}

impl fmt::Display for RowError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Conflict => f.write_str("someone else changed this first"),
            Self::Unsure(why) => write!(f, "the store did not confirm the change: {why}"),
            Self::Damaged(key) => write!(f, "cannot read the saved record {key}"),
            Self::Invalid(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for RowError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// 1 when the row is created, and one more with each change.
    pub version: u64,
    pub body: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub key: String,
    /// The version this change replaces. 0 means that there is no row yet.
    pub expect: u64,
    /// `None` removes the row.
    pub body: Option<String>,
}

impl Change {
    /// Save `value` as JSON.
    ///
    /// # Errors
    /// [`RowError::Damaged`] if the value cannot be written as JSON.
    pub fn put(key: String, expect: u64, value: &impl Serialize) -> Result<Self, RowError> {
        let body = serde_json::to_string(value).map_err(|_| RowError::Damaged(key.clone()))?;
        Ok(Self {
            key,
            expect,
            body: Some(body),
        })
    }

    #[must_use]
    pub fn remove(key: String, expect: u64) -> Self {
        Self {
            key,
            expect,
            body: None,
        }
    }
}

/// A map of text to text with one atomic, durable change at a time.
pub trait RowStore: Send + Sync {
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<Row>, RowError>>;
    /// Every row whose key starts with `prefix`, in the byte order of the keys.
    fn scan<'a>(&'a self, prefix: &'a str) -> BoxFuture<'a, Result<Vec<(String, Row)>, RowError>>;
    /// Save all changes or none. Return [`RowError::Conflict`] if any row has another
    /// version than expected, and [`RowError::Unsure`] if the result is unknown.
    fn commit(&self, changes: Vec<Change>) -> BoxFuture<'_, Result<(), RowError>>;
    /// Whether a commit that returned survives a crash. Answer `false` while an
    /// outer transaction is open, because a crash then takes the commit back.
    /// Nothing is sent outward through such a store.
    fn durable(&self) -> bool;
    /// The delivery ledger that stays as it is when a backup brings these rows back.
    /// Without one, a delivery that the backup does not know looks like a new one.
    fn attempts(&self) -> Option<&dyn Attempts> {
        None
    }
}

/// What the parts make of rows that came back from a backup.
///
/// The backup is older than what the product did after it. A store calls this once
/// for each restore, in one transaction and before anyone else reads the rows, so
/// that nothing in them happens for a second time. The core chooses it, since only
/// the core knows which parts keep rows there.
pub trait Settle: Send + Sync {
    /// Send nothing from here. An error takes every change back, and the next
    /// opening tries again.
    fn settle<'a>(
        &'a self,
        store: &'a dyn RowStore,
        now: At,
    ) -> BoxFuture<'a, Result<(), RowError>>;
}

/// What a record is about, by the ID that the product gave it. It stands for every
/// row that the parts keep under this ID, also those still to come.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Subject<'a> {
    /// A schedule with its fires.
    Schedule(&'a str),
    /// A delivery with its notice.
    Delivery(&'a str),
    /// A question, by the ID of its card.
    Approval(&'a str),
    /// A message that waits for the product. That it was seen stays recorded, so
    /// the provider cannot bring it back.
    Message { channel: &'a str, id: &'a str },
}

/// The name under which a store ties the subject to its sources. Stored, so it
/// never changes.
impl fmt::Display for Subject<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Schedule(id) => write!(f, "clock/{id}"),
            Self::Delivery(id) => write!(f, "delivery/{id}"),
            Self::Approval(id) => write!(f, "approval/{id}"),
            Self::Message { channel, id } => write!(f, "channel/{channel}/{id}"),
        }
    }
}

const LONGEST_ID: usize = 512;

/// Check an ID before it becomes part of a key.
///
/// # Errors
/// [`RowError::Invalid`] if it is blank, too long or holds a control character.
pub fn named(id: &str) -> Result<(), RowError> {
    if id.trim().is_empty() || id.len() > LONGEST_ID || id.contains(char::is_control) {
        return Err(RowError::Invalid(
            "an ID needs 1 to 512 bytes without control characters",
        ));
    }
    Ok(())
}

/// SHA-256 in lowercase hexadecimal digits.
#[must_use]
pub fn sha256(bytes: &[u8]) -> String {
    base16ct::lower::encode_string(&Sha256::digest(bytes))
}

fn parse<T: DeserializeOwned>(key: &str, row: &Row) -> Result<T, RowError> {
    serde_json::from_str(&row.body).map_err(|_| RowError::Damaged(key.into()))
}

/// One row with its version.
///
/// # Errors
/// Fails if the store does or the row is unreadable.
pub async fn read<T: DeserializeOwned>(
    store: &dyn RowStore,
    key: &str,
) -> Result<Option<(u64, T)>, RowError> {
    let row = store.get(key).await?;
    row.map(|row| Ok((row.version, parse(key, &row)?)))
        .transpose()
}

/// Every row under `prefix` with its key and version.
///
/// # Errors
/// Fails if the store does or a row is unreadable.
pub async fn list<T: DeserializeOwned>(
    store: &dyn RowStore,
    prefix: &str,
) -> Result<Vec<(String, u64, T)>, RowError> {
    let rows = store.scan(prefix).await?;
    rows.into_iter()
        .map(|(key, row)| {
            let value = parse(&key, &row)?;
            Ok((key, row.version, value))
        })
        .collect()
}

/// Drop a row. One that is gone already is fine.
///
/// # Errors
/// Fails if the store does.
pub async fn clear(store: &dyn RowStore, key: &str) -> Result<(), RowError> {
    let once = async || match store.get(key).await? {
        Some(row) => {
            let change = Change::remove(key.into(), row.version);
            store.commit(vec![change]).await
        }
        None => Ok(()),
    };
    again!(RowError, once())
}

/// Run `$once` again while another writer was faster, at most 16 more times.
/// `$error` is the error type of the caller, with a variant `Conflict`.
#[doc(hidden)]
#[macro_export]
macro_rules! __rows_again {
    ($error:ident, $once:expr) => {{
        let mut tries = 0;
        loop {
            match $once.await {
                Err($error::Conflict) if tries < 16 => tries += 1,
                done => break done,
            }
        }
    }};
}
pub use crate::__rows_again as again;

#[cfg(test)]
mod tests {
    use super::{Subject, named, sha256};

    #[test]
    fn stored_names_and_digests_stay_as_they_are() {
        // `psyche_backend.subject` makes the same names from the keys of the rows.
        let names = [
            (Subject::Schedule("a"), "clock/a"),
            (Subject::Delivery("a/b"), "delivery/a/b"),
            (Subject::Approval("c"), "approval/c"),
            (
                Subject::Message {
                    channel: "post",
                    id: "7",
                },
                "channel/post/7",
            ),
        ];
        for (subject, name) in names {
            assert_eq!(subject.to_string(), name);
        }
        assert_eq!(
            sha256(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn an_id_is_short_text_on_one_line() {
        assert!(named("답장 7").is_ok() && named(&"a".repeat(512)).is_ok());
        for bad in ["", "  ", "a\nb", "a\0", &"a".repeat(513)] {
            assert!(named(bad).is_err(), "{bad:?}");
        }
    }
}
