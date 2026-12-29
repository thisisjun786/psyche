// SPDX-License-Identifier: AGPL-3.0-only
//! The lifecycle of one open decision: when to review it, when it lapses and
//! what the user's answer did to it. Pure state. The host stores it beside the
//! source, supplies the time and keeps withdrawn or unreadable sources away.
//!
//! Only trusted host code may build an [`Event`] or read back a [`Decision`].
//! Neither may come from model output. A judgment model can at most cause
//! [`Decision::candidate`].
//!
//! `exempt` is true for a pinned or permanent record. It lifts only the open
//! deadline. Every bound is inclusive: a 90-day review is due on day 90.
use super::claim::Moment;
use serde::{Deserialize, Serialize};

pub(super) const DAY_MS: i64 = 24 * 60 * 60 * 1_000;
/// From registration to the first review.
pub const REVIEW_AFTER_MS: i64 = 90 * DAY_MS;
/// From registration to a health warning.
pub const WARN_AFTER_MS: i64 = 183 * DAY_MS;
/// From registration to expiry, unless exempt.
pub const EXPIRE_AFTER_MS: i64 = 365 * DAY_MS;
/// From a confirmed delivery to the next question.
pub const ASK_AGAIN_AFTER_MS: i64 = 14 * DAY_MS;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// Found by a judgment model. It is not on the open list.
    Candidate,
    Unresolved,
    Confirmed,
    Discarded,
}

/// Who may turn a candidate into an open decision.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Confirmer {
    User,
    Core,
}

/// How a decision reached the open list.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Registration {
    /// Marked `unresolved` outright.
    Explicit,
    /// A candidate that someone confirmed.
    Confirmed(Confirmer),
}

/// What the host has authenticated. Putting a question into a model request,
/// or failing to deliver it, is not an event.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Event {
    /// Put a candidate on the open list. Its deadlines start now.
    Register(Confirmer),
    /// The question reached the user at this time, according to a receipt.
    Delivered { at: Moment },
    /// The user settled the decision.
    Confirm,
    /// The user wants to decide later. No deadline moves.
    KeepDeferred,
    /// The user dropped the decision, or rejected a candidate.
    Discard,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Decision {
    status: Status,
    registration: Option<Registration>,
    /// When it was noted as a candidate, then when it was registered.
    opened_at: Moment,
    review_due_at: Moment,
    open_expires_at: Moment,
    last_asked_at: Option<Moment>,
    /// The latest receipt's own time, to recognize a repeat.
    last_receipt_at: Option<Moment>,
    deferred_at: Option<Moment>,
}

fn after(at: Moment, ms: i64) -> Moment {
    Moment(at.0.saturating_add(ms))
}

impl Decision {
    /// Explicitly registered as open.
    pub fn unresolved(at: Moment) -> Self {
        Self::new(Status::Unresolved, Some(Registration::Explicit), at)
    }

    /// Detected automatically. It stays off the open list until
    /// [`Event::Register`].
    pub fn candidate(at: Moment) -> Self {
        Self::new(Status::Candidate, None, at)
    }

    fn new(status: Status, registration: Option<Registration>, at: Moment) -> Self {
        Self {
            status,
            registration,
            opened_at: at,
            review_due_at: after(at, REVIEW_AFTER_MS),
            open_expires_at: after(at, EXPIRE_AFTER_MS),
            last_asked_at: None,
            last_receipt_at: None,
            deferred_at: None,
        }
    }

    /// The stored status. Combine it with [`Self::expired`] for the open list.
    pub fn status(&self) -> Status {
        self.status
    }

    pub fn registration(&self) -> Option<Registration> {
        self.registration
    }

    /// When it was registered, or noted if it is still a candidate.
    pub fn opened_at(&self) -> Moment {
        self.opened_at
    }

    /// Order eligible decisions by this, earliest first. A candidate's date is
    /// provisional, since registration sets it again.
    pub fn review_due_at(&self) -> Moment {
        self.review_due_at
    }

    pub fn open_expires_at(&self) -> Moment {
        self.open_expires_at
    }

    /// The latest confirmed delivery to the user.
    pub fn last_asked_at(&self) -> Option<Moment> {
        self.last_asked_at
    }

    /// When the user last chose to keep it deferred.
    pub fn deferred_at(&self) -> Option<Moment> {
        self.deferred_at
    }

    /// A candidate or open decision has passed its deadline. Settled ones
    /// never expire here. Expiry takes it off the open list and does not
    /// authorize deleting the source.
    pub fn expired(&self, now: Moment, exempt: bool) -> bool {
        matches!(self.status, Status::Candidate | Status::Unresolved)
            && !exempt
            && now >= self.open_expires_at
    }

    /// May be asked about now: open, due for review and not in the cooldown.
    pub fn eligible(&self, now: Moment, exempt: bool) -> bool {
        self.open(now, exempt)
            && now >= self.review_due_at
            && self
                .last_asked_at
                .is_none_or(|asked| now >= after(asked, ASK_AGAIN_AFTER_MS))
    }

    /// True is a warning that this has been open for too long. It must never
    /// fail a health check.
    pub fn doctor(&self, now: Moment, exempt: bool) -> bool {
        self.open(now, exempt) && now >= after(self.opened_at, WARN_AFTER_MS)
    }

    fn open(&self, now: Moment, exempt: bool) -> bool {
        self.status == Status::Unresolved && !self.expired(now, exempt)
    }

    /// Apply one trusted event. True means the state changed and needs saving.
    /// False leaves it untouched: the event was a repeat or does not fit the
    /// status, or the decision had expired.
    #[must_use = "save the decision when it changed"]
    pub fn apply(&mut self, event: Event, now: Moment, exempt: bool) -> bool {
        if self.expired(now, exempt) {
            return false;
        }
        match (self.status, event) {
            (Status::Candidate, Event::Register(by)) => {
                *self = Self::new(Status::Unresolved, Some(Registration::Confirmed(by)), now);
                true
            }
            (Status::Unresolved, Event::Delivered { at }) => {
                // A receipt from a fast clock must not lengthen the cooldown,
                // nor may the same one start it again.
                let asked = at.min(now);
                let new = self.last_receipt_at != Some(at)
                    && asked >= self.opened_at
                    && advance(&mut self.last_asked_at, asked);
                if new {
                    self.last_receipt_at = Some(at);
                }
                new
            }
            (Status::Unresolved, Event::KeepDeferred) => advance(&mut self.deferred_at, now),
            (Status::Unresolved, Event::Confirm) => {
                self.status = Status::Confirmed;
                true
            }
            (Status::Candidate | Status::Unresolved, Event::Discard) => {
                self.status = Status::Discarded;
                true
            }
            _ => false,
        }
    }
}

/// Repeated and out-of-order times change nothing.
fn advance(last: &mut Option<Moment>, at: Moment) -> bool {
    let later = last.is_none_or(|last| at > last);
    if later {
        *last = Some(at);
    }
    later
}

#[cfg(test)]
mod tests;
