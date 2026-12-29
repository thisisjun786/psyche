// SPDX-License-Identifier: AGPL-3.0-only
//! Modified from the World runner for the Icarus private worker contract.
#![forbid(unsafe_code)]

mod context;
mod draw;
pub mod life;
mod patience;
mod prose;
mod schedule;
pub use context::{Memories, Memory, changed_hint};
pub use draw::World;
pub use schedule::*;
