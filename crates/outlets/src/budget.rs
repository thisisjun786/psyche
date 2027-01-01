// SPDX-License-Identifier: AGPL-3.0-only
//! What background work asks before a send and says after it. The host counts.
//! Psyche's own count refuses nothing because of its size. A product that wants
//! a limit brings an [`Allowance`] that has one.
pub use psys_types::BudgetStop as Deferred;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

mod charge;
pub use charge::Charge;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Task {
    Foreground,
    Memory,
    World,
    Periodic,
    Summary,
    Judgment,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Completion {
    Completed,
    Failed,
    Interrupted,
}

/// A count shared by every sender of one session.
pub trait Allowance: Send + Sync {
    /// Asked before anything is sent.
    fn admit(self: Arc<Self>, task: Task) -> Result<Box<dyn Settle>, Deferred>;
}

/// One admitted send. Settle it even after cancellation to release its slot.
#[must_use = "settle the send, including cancellation, to release its slot"]
pub trait Settle: Send {
    fn settle(self: Box<Self>, charge: Charge, completion: Completion);
}
