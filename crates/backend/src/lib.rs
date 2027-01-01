// SPDX-License-Identifier: AGPL-3.0-only
#![forbid(unsafe_code)]
#![doc = include_str!("../README.md")]

pub mod approval;
#[cfg(feature = "channel")]
pub mod channel;
pub mod clock;
mod cron;
#[cfg(feature = "channel")]
pub mod delivery;
mod restored;
pub mod store;

use approval::Ending;
use psys_outlets::rows::RowError;
pub use restored::Restored;

/// Where the delivery ledger lists what is still to be sent.
const OPEN: &str = "delivery/open/";

/// Why nothing happened. Only [`Error::Unsure`] leaves that open.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("someone else changed this first")]
    Conflict,
    /// The change may or may not be saved. Read again before acting.
    #[error("the store did not confirm the change: {0}")]
    Unsure(String),
    #[error("cannot read the saved record {0}")]
    Damaged(String),
    #[error("{0}")]
    Invalid(&'static str),
    #[error("there is nothing with this ID")]
    NoSuch,
    #[error("this schedule was cancelled")]
    Cancelled,
    #[error("this ID already names other content")]
    ReusedId,
    #[error("the last attempt may have arrived: look for it before sending again")]
    CheckFirst,
    /// The record of an attempt could vanish in a crash, and the message with it
    /// would be sent again.
    #[error("commit the open transaction before sending")]
    NotDurable,
    #[error("an attempt is under way")]
    InFlight,
    #[error("this delivery has ended")]
    Finished,
    #[error("the channel asked to wait until {0}")]
    NotYet(u64),
    #[error("no channel with the name {0} is registered")]
    NoChannel(String),
    #[error("the channel could not be read: {0}")]
    Channel(String),
    /// The ledger of attempts was not read or written. Before an attempt this means
    /// that nothing was sent, and the delivery waits. After one, its result is in the
    /// record of the delivery alone.
    #[error("the delivery ledger did not take this: {0}")]
    Ledger(String),
    /// Nothing was sent. The delivery stays as it is.
    #[error("the words of the message could not be read: {0}")]
    Payload(String),
    #[error("this approver may not decide here")]
    Unauthorized,
    #[error("the act is now at revision {current}")]
    Stale { current: u64 },
    #[error("this is not the content the person saw")]
    Changed,
    #[error("the question expired without an answer")]
    Expired,
    #[error("already resolved")]
    AlreadyResolved(Ending),
}

impl From<RowError> for Error {
    fn from(error: RowError) -> Self {
        match error {
            RowError::Conflict => Self::Conflict,
            RowError::Unsure(why) => Self::Unsure(why),
            RowError::Damaged(key) => Self::Damaged(key),
            RowError::Invalid(why) => Self::Invalid(why),
        }
    }
}

/// For a part that answers a store, such as [`Restored`].
impl From<Error> for RowError {
    fn from(error: Error) -> Self {
        match error {
            Error::Conflict => Self::Conflict,
            Error::Unsure(why) => Self::Unsure(why),
            Error::Damaged(key) => Self::Damaged(key),
            Error::Invalid(why) => Self::Invalid(why),
            other => Self::Unsure(other.to_string()),
        }
    }
}
