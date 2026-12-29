// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
#![forbid(unsafe_code)]
#![doc = include_str!("../README.md")]

pub mod assembly;
mod background;
mod bridge;
mod calls;
mod children;
pub mod cli;
pub mod completion;
pub mod config;
pub mod controller;
mod cradle;
pub mod database;
pub mod doctor;
mod evidence;
mod exclusions;
mod forget;
pub mod guides;
mod hands;
mod hygiene;
mod index;
pub mod initiative;
pub mod input;
pub mod key;
pub mod lines;
pub mod listing;
pub mod live;
mod memory;
mod memory_tools;
pub mod models;
mod pieria;
pub mod product;
pub mod program;
pub mod protocol;
mod recall;
pub mod recovery_sessions;
mod seat;
pub mod session;
mod signals;
pub mod subscription;
mod t3;
#[cfg(target_os = "linux")]
pub mod t3_worker;
