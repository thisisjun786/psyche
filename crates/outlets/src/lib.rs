// SPDX-License-Identifier: AGPL-3.0-only
//! The contracts between Icarus and what is plugged into it. Shapes only: nothing here does input or output.
#![forbid(unsafe_code)]
pub use corpus::Corpus;
pub use embed::{Embed, Embedding, PortError, Space, Use};
pub use psys_types::{At, Cancel, FileRef, Json, Owner};
pub use relevance::{Focus, Relevance, RelevanceRequest};
pub use rerank::{Ranked, Rerank};
use std::{future::Future, pin::Pin};
pub use store::Store;
#[cfg(feature = "requests")]
pub mod adapter;
#[cfg(feature = "requests")]
pub mod budget;
#[cfg(feature = "projections")]
pub mod canon;
#[cfg(feature = "requests")]
pub mod capability;
#[cfg(feature = "catalog")]
pub mod catalog;
pub mod commit;
#[cfg(feature = "projections")]
pub mod conduct;
pub mod contract;
pub mod corpus;
pub mod delayed;
pub mod delivery;
pub mod driver_seat_test;
pub mod embed;
#[cfg(feature = "envelopes")]
pub mod envelope;
#[cfg(any(feature = "host", test))]
pub mod host;
#[cfg(feature = "requests")]
pub mod image;
pub mod judgment;
pub mod media;
pub mod model;
pub mod original;
#[path = "engine.rs"]
pub mod outlets;
pub mod past;
pub mod plug_test;
#[cfg(feature = "projections")]
pub mod projection;
#[cfg(feature = "projections")]
pub mod projection_test;
#[cfg(feature = "requests")]
pub mod receipt;
pub mod relevance;
#[cfg(feature = "requests")]
pub mod replay;
pub mod rerank;
pub mod retry;
#[cfg(feature = "rows")]
pub mod rows;
pub mod run;
pub mod script;
pub mod seat;
pub mod seat_test;
#[cfg(feature = "signatures")]
pub mod signature;
pub mod store;
pub mod stream;
#[cfg(feature = "requests")]
pub mod thinking;
#[cfg(feature = "requests")]
pub mod usage;
pub mod voice;
#[cfg(feature = "requests")]
pub mod wire;
pub mod worker;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
