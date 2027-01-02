// SPDX-License-Identifier: AGPL-3.0-only
#![forbid(unsafe_code)]
#![doc = include_str!("../README.md")]

mod accessory;
mod bridge;
mod browsing;
mod calls;
mod catalog;
pub mod cli;
mod clotho;
mod cloud;
pub mod completion;
pub mod config;
mod connections;
mod contexts;
pub mod controller;
pub mod corpus;
pub mod database;
mod debug;
mod declared;
mod desktop;
pub mod directory;
pub mod doctor;
mod door;
mod external;
pub mod files;
pub mod fleet;
mod forget;
pub mod git;
mod goals;
pub mod guide;
pub mod guides;
mod hands;
pub mod hub;
mod hygiene;
mod index;
pub mod initiative;
pub mod input;
pub mod journals;
pub mod key;
pub mod lines;
pub mod listing;
pub mod live;
pub mod mail;
mod map;
mod memory;
pub mod models;
mod note;
mod opengateway;
pub mod originals;
mod packs;
mod pieria;
mod prices;
pub mod product;
pub mod program;
mod project;
pub mod protocol;
mod provider_auth;
mod recall;
pub mod recovery_sessions;
pub mod scenarios;
mod screens;
mod seat;
pub mod session;
mod signals;
mod status;
mod stencil;
pub mod subscription;
mod t3;
#[cfg(target_os = "linux")]
pub mod t3_worker;
pub mod telegram;
mod views;
mod voice;
mod windows;
mod words;
mod workflow;

/// The kit's reports go to the person as this program's own diagnostics.
pub(crate) fn report() -> psys_kit::Report {
    std::sync::Arc::new(|line| eprintln!("psyche: {line}"))
}
