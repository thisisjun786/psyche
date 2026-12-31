// SPDX-License-Identifier: AGPL-3.0-only
//! Work handed from one app to another on the same computer.
//!
//! The app that asks keeps an [`Outbox`] and the app that takes the work keeps
//! an [`Inbox`]. Both are plain ledgers: they send nothing, run nothing and
//! grant nothing. Save a ledger after each change and before acting on what the
//! call returned. A ledger read back from storage treats whatever was under way
//! as unknown, so a crash cannot repeat work.
//!
//! No frame carries memory, private records, internal instructions or
//! permissions. The frames have no field for them, unknown fields are refused,
//! and packing refuses private items. The host's screen checks the free text.
//!
//! A [`Parcel`] is not a frame. It moves a job between two workers of one hub.
use serde::{Deserialize, Serialize};

mod bundle;
mod parcel;
mod receiving;
mod sending;

pub use bundle::{
    Check, File, Item, MAX_TEXT_BYTES, Notes, Offer, Origin, Outcome, Pending, Private, Report,
    Request, Result, Screen, Subject,
};
pub use parcel::{Attachment, Blob, Code, Parcel, ParcelLimits};
pub use receiving::{Inbox, Key, Working};
pub use sending::{Answer, Outbox, Side, State};

/// Both apps must speak exactly this contract while it is unstable.
pub const CONTRACT: &str = "handoff-unstable-1";

/// The first frame in each direction. It accepts unknown and missing fields so
/// that a newer app still gets a reasoned refusal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    #[serde(default)]
    pub contract: String,
    #[serde(default)]
    pub app: String,
    /// What the app's agent can do for others. This grants nothing.
    #[serde(default)]
    pub abilities: Vec<String>,
}

impl Hello {
    pub fn new(app: &str, abilities: &[&str]) -> Self {
        Self {
            contract: CONTRACT.into(),
            app: app.into(),
            abilities: abilities.iter().map(|a| a.to_string()).collect(),
        }
    }
}

/// Two apps that speak the same contract. Every exchange needs one, so nothing
/// can be offered before the versions and the identity were checked.
#[derive(Clone, Debug)]
pub struct Link {
    ours: Hello,
    peer: Hello,
}

impl Link {
    /// `authenticated` is the app the host itself recognized at the other end.
    /// A name that a peer only claims is not enough.
    pub fn open(
        ours: &Hello,
        theirs: &Hello,
        authenticated: &str,
    ) -> std::result::Result<Self, Refusal> {
        if ours.contract != theirs.contract || ours.contract != CONTRACT {
            return Err(Refusal::Contract {
                ours: ours.contract.clone(),
                theirs: theirs.contract.clone(),
            });
        }
        if authenticated.trim().is_empty() || theirs.app != authenticated {
            return Err(Refusal::Identity);
        }
        Ok(Self {
            ours: ours.clone(),
            peer: theirs.clone(),
        })
    }

    pub fn peer(&self) -> &str {
        &self.peer.app
    }
}

/// From the app that asks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Message {
    Offer(Box<Request>),
    /// Ask what became of a request without repeating it.
    Inquire {
        id: String,
        /// The send this asks about. An `Unknown` reply repeats it.
        attempt: u32,
    },
    Stop {
        id: String,
    },
}

/// From the app that takes the work.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reply {
    pub id: String,
    pub status: Status,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Status {
    /// No such request arrived. It would be taken if it came now.
    Unknown {
        attempt: u32,
    },
    /// It was stopped before it arrived and will be ignored if it still comes.
    NeverReceived,
    /// Waiting for the person or the core of the receiving app.
    Waiting,
    Declined(Decline),
    /// Accepted. The receiving app is now responsible.
    Running,
    /// The receiving app restarted and is finding out what happened.
    Checking,
    /// The stop arrived. Something may still be at work.
    Stopping,
    /// The work and everything it started has ended, without a result.
    Stopped,
    Finished(Box<Report>),
}

/// A closed list, so that a refusal cannot quote anything private.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decline {
    Person,
    Core,
    /// The app never said its agent can do this.
    Ability,
    /// The request breaks a rule of the contract.
    Invalid,
    /// The ID already names other work.
    ReusedId,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    #[error("the apps speak different handoff contracts: ours is {ours:?}, theirs is {theirs:?}")]
    Contract { ours: String, theirs: String },
    #[error("the other app is not the one the host recognized")]
    Identity,
    #[error("the other app does not offer this ability")]
    Ability,
    #[error("{part} would carry {kind:?}, which stays in its own app")]
    Private { part: &'static str, kind: Private },
    #[error("a requested file is missing, or its name is not unique")]
    File,
    #[error("{0} is blank, unsafe or repeated")]
    Invalid(&'static str),
    #[error("the text exceeds {MAX_TEXT_BYTES} bytes")]
    TooLarge,
    #[error("the parcel has more files or bytes than allowed")]
    ParcelTooLarge,
    #[error("this ID was already used")]
    ReusedId,
    #[error("no such handoff with this app")]
    NoSuchWork,
    #[error("the current state does not allow this")]
    State,
    #[error("the outcome of the last send is unknown: inquire first")]
    Unsure,
    #[error("the other app no longer knows work it had received: check what it did")]
    Forgotten,
    #[error("only this app's own person can approve")]
    Person,
    #[error("the person has not approved this")]
    NotApproved,
    #[error("the work is stopping")]
    Stopping,
    #[error("work it started has not ended")]
    StillWorking,
    #[error("someone else is waiting for this answer now")]
    Holder,
}
