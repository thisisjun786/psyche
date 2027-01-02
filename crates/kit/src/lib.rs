// SPDX-License-Identifier: AGPL-3.0-only
#![forbid(unsafe_code)]
#![doc = include_str!("../README.md")]

pub mod actions;
pub mod advisor;
pub mod assembly;
pub mod background;
pub mod boundary;
pub mod browser;
pub mod children;
#[cfg(feature = "tools")]
pub mod code_mode;
pub mod contexts;
#[cfg(feature = "tools")]
pub mod copies;
pub mod core;
pub mod desktop;
pub mod engines;
pub mod evidence;
pub mod exclusions;
pub mod external;
pub mod forge;
pub mod forget;
pub mod glance;
pub mod guide;
pub mod hands;
pub mod judgments;
pub mod look_back;
pub mod node;
pub mod originals;
#[cfg(feature = "tools")]
pub mod outline;
pub mod persona;
pub mod project;
pub mod provider_auth;
pub mod scenario;
pub mod seat;
pub mod seat_test;
pub mod served;
#[cfg(feature = "tools")]
pub mod slots;
pub mod space;
pub mod status;
pub mod tool_help;
pub mod work_list;

#[cfg(feature = "tools")]
pub use psys_tools::outbound;

use std::sync::Arc;

/// Where the kit writes one line for the person who runs the product. A line
/// never holds conversation text, a credential or a provider reply.
pub type Report = Arc<dyn Fn(&str) + Send + Sync>;

#[cfg(test)]
mod fixture;
