// SPDX-License-Identifier: AGPL-3.0-only
//! What background work asks of a shared spending limit. The host owns the
//! ledger. A caller only admits a send and settles it.
pub use psyche_types::BudgetStop as Deferred;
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

/// A ledger shared by every sender of one session.
pub trait Allowance: Send + Sync {
    /// Keep part of each window for judgments. Repeating this changes nothing.
    fn reserve_judgments(&self);
    /// Record the admission before anything is sent.
    fn admit(self: Arc<Self>, task: Task) -> Result<Box<dyn Settle>, Deferred>;
}

/// One admitted send. Settle it even after cancellation to release its slot.
#[must_use = "settle the send, including cancellation, to release its slot"]
pub trait Settle: Send {
    fn settle(self: Box<Self>, charge: Charge, completion: Completion);
}
