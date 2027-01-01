// SPDX-License-Identifier: AGPL-3.0-only
//! Clotho, the space engine. A core attaches the spaces it needs to a [`space::Kernel`]: the
//! village in [`life`], which is always fiction, and rooms where agents consult on real work.
//! Clotho has no persona, runs no tool, keeps no time and approves nothing. How people are comes
//! through [`Voices`], and whatever a space agrees on is a proposal to the core.
//!
//! Modified from the World runner for the Icarus private worker contract.
#![forbid(unsafe_code)]

mod context;
mod draw;
pub mod life;
mod patience;
mod prose;
mod schedule;
pub mod space;
mod stream;
#[cfg(test)]
#[path = "../tests/support/mod.rs"]
mod support;
mod voices;
pub use context::{Memories, Memory};
pub use draw::World;
pub use schedule::*;
pub use voices::{Ended, Scene, Spoke, Took, Toward, Voice, Voices};
