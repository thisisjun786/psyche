// SPDX-License-Identifier: AGPL-3.0-only
#![forbid(unsafe_code)]
#![doc = include_str!("../README.md")]

pub mod approval;
pub mod channel;
pub mod clock;
mod cron;
pub mod delivery;
pub mod store;

use approval::Ending;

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

const LONGEST_ID: usize = 512;

fn named(id: &str) -> Result<(), Error> {
    if id.trim().is_empty() || id.len() > LONGEST_ID || id.contains(char::is_control) {
        return Err(Error::Invalid(
            "an ID needs 1 to 512 bytes without control characters",
        ));
    }
    Ok(())
}

/// Read again and repeat while another writer was faster.
macro_rules! again {
    ($once:expr) => {{
        let mut tries = 0;
        loop {
            match $once.await {
                Err($crate::Error::Conflict) if tries < 16 => tries += 1,
                done => break done,
            }
        }
    }};
}
use again;
