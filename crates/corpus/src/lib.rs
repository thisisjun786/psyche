// SPDX-License-Identifier: AGPL-3.0-only
//! Collects what an agent did and how people took it, to teach models later. It
//! stands apart from the ledger: nothing in a conversation waits for it, and
//! nothing that runs can read it back.
//!
//! - [`Collector`] is the port that a host hands to its parts. It never waits.
//! - [`journal`] and [`seat`] make steps from records that exist anyway, so
//!   collecting asks no model anything.
//! - [`Store`] is where they go. `psys-corpus-pg` keeps them in PostgreSQL.
//! - [`export`] chooses what to take out. An original that was deleted or changed
//!   since is simply not there.
mod collect;
pub mod export;
pub mod journal;
mod print;
pub mod seat;
mod store;

pub use collect::{Collector, Health, Worker};
pub use print::{fingerprint, sha256, step_id};
pub use store::{Batch, Fault, Kept, Reached, Store};
