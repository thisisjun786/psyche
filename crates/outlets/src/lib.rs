// SPDX-License-Identifier: MIT
//! The contracts between Icarus and what is plugged into it. Shapes only: nothing here does input or output.
#![forbid(unsafe_code)]
pub use embed::{Embed, PortError, Use};
pub use psyche_types::{At, Cancel, Json, Owner};
use std::{future::Future, pin::Pin};
pub use store::Store;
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
pub mod judgment;
pub mod model;
#[path = "engine.rs"]
pub mod outlets;
pub mod past;
pub mod plug_test;
#[cfg(feature = "requests")]
pub mod replay;
pub mod run;
pub mod seat;
pub mod seat_test;
pub mod store;
#[cfg(feature = "requests")]
pub mod thinking;
#[cfg(feature = "requests")]
pub mod usage;
#[cfg(feature = "requests")]
pub mod wire;
pub mod worker;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
