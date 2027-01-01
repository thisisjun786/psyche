// SPDX-License-Identifier: AGPL-3.0-only
#![forbid(unsafe_code)]
#![doc = include_str!("../README.md")]

mod desktop;
mod read;
mod screen;
mod wire;

pub use desktop::{Desktop, Permissions, Window, WindowId};
pub use screen::Screen;
