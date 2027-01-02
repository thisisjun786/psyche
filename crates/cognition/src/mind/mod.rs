// SPDX-License-Identifier: AGPL-3.0-only
//! Moirai's ledger of claims. `claim` is what is kept, `ports` is what the host supplies,
//! `thought` is the form of all later understanding.
pub mod authority;
pub mod claim;
pub mod concept;
pub mod decision;
pub mod deleted;
pub mod directory;
pub mod edit;
pub mod engine;
pub mod external;
pub mod form;
pub mod hygiene;
pub mod hypothesis;
mod idle;
pub mod korean;
pub mod page;
pub mod period;
pub mod ports;
pub mod reading;
pub mod recall;
mod subject;
pub mod thought;
pub mod workspace;

#[cfg(test)]
mod clock;

#[cfg(test)]
use clock::now;

#[cfg(not(test))]
#[inline]
fn now() -> std::time::Instant {
    std::time::Instant::now()
}
