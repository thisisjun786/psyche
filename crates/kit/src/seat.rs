// SPDX-License-Identifier: AGPL-3.0-only
//! Everything a core asks of the storage behind its engines.
use psyche_outlets::seat::{DriverSeat, SessionSeat, SourceSeat};

/// One seat shared by the memory actions, the background workers and a
/// withdrawal. An engine only ever receives the narrower `Commit`.
pub trait CoreSeat: SourceSeat + DriverSeat + SessionSeat {}
impl<T: SourceSeat + DriverSeat + SessionSeat> CoreSeat for T {}
