// SPDX-License-Identifier: AGPL-3.0-only
#![forbid(unsafe_code)]
#![doc = include_str!("../README.md")]

mod browser;
mod dial;
mod keys;
mod launch;
mod operate;
mod page;
mod profile;
mod read;
mod tabs;
mod wire;

pub use browser::{Browser, Cookies, Tab};
pub use launch::{Launch, chromium};
pub use page::Page;
