// SPDX-License-Identifier: AGPL-3.0-only
//! The contracts between Icarus and what is plugged into it. Shapes only: nothing here does input or output.
#![forbid(unsafe_code)]
pub use embed::{Embed, Embedding, PortError, Space, Use};
pub use psys_types::{At, Cancel, Json, Owner};
pub use relevance::{Focus, Relevance, RelevanceRequest};
pub use rerank::{Ranked, Rerank};
use std::{future::Future, pin::Pin};
pub use store::Store;
#[cfg(feature = "requests")]
pub mod adapter;
#[cfg(feature = "requests")]
pub mod budget;
#[cfg(feature = "requests")]
pub mod capability;
pub mod commit;
pub mod contract;
pub mod driver_seat_test;
pub mod embed;
#[cfg(any(feature = "host", test))]
pub mod host;
#[cfg(feature = "requests")]
pub mod image;
pub mod judgment;
pub mod model;
#[path = "engine.rs"]
pub mod outlets;
pub mod past;
pub mod plug_test;
#[cfg(feature = "requests")]
pub mod receipt;
pub mod relevance;
#[cfg(feature = "requests")]
pub mod replay;
pub mod rerank;
pub mod retry;
pub mod run;
pub mod script;
pub mod seat;
pub mod seat_test;
#[cfg(feature = "signatures")]
pub mod signature;
pub mod store;
#[cfg(feature = "requests")]
pub mod thinking;
#[cfg(feature = "requests")]
pub mod usage;
#[cfg(feature = "requests")]
pub mod wire;
pub mod worker;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
