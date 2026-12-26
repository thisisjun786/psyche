// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Session directory shared by the local CLI and its live backend.
use crate::{
    cli::Exit,
    hands,
    listing::{CacheReceipt, Row},
    program::Failure,
};
use psyche_outlets::store::StoreError;
use psyche_record::{Session, Sessions};
use psyche_types::{Entry, Owner, RunId, SessionKey};
use std::path::Path;

/// All CLI commands use the same local identity.
#[must_use]
pub fn owner() -> Owner {
    Owner::new("psyche", "local", "core").expect("all three fixed owner names are nonblank")
}

/// Identify a session under the local owner.
#[must_use]
pub fn key(name: &str) -> SessionKey {
    SessionKey {
        owner: owner(),
        name: name.into(),
    }
}

fn failure(error: StoreError) -> Failure {
    match error {
        StoreError::Taken => Failure::new(Exit::Session, "session is busy or already exists"),
        StoreError::Damaged { .. } => Failure::new(Exit::Session, "damaged or unsettled session"),
        StoreError::Newer { .. } => Failure::new(Exit::Session, "session requires a newer version"),
        StoreError::Unsure(_) => Failure::new(Exit::Failed, "session storage failed"),
    }
}

/// List this owner's sessions, including damaged journals.
///
/// # Errors
/// Returns a failure if the directory cannot be read.
pub fn list(dir: &Path) -> Result<Vec<Row>, Failure> {
    Ok(Sessions::at(dir)
        .list(&owner())
        .map_err(failure)?
        .into_iter()
        .map(|info| Row {
            id: info.key.name,
            title: info.title,
            started: info.started.map_or(0, |at| at.0),
            last: info.last.map_or(0, |at| at.0),
            end: info.ended.unwrap_or_default(),
            damaged: info.damaged,
        })
        .collect())
}

/// Fork through the last typed entry while holding the source writer lock.
///
/// # Errors
/// Fails on an unavailable or unsettled source or an occupied destination.
pub fn fork(dir: &Path, from: &str, to: &str) -> Result<(), Failure> {
    let sessions = Sessions::at(dir);
    let source = key(from);
    let store = sessions
        .resume(&source)
        .map_err(|e| Failure(Exit::Session, e.to_string()))?;
    let source_error = |error| Failure(Exit::Session, failure(error).1);
    let runtime = tokio::runtime::Builder::new_current_thread().build()?;
    // Opening requires a run ID. No events are appended to the source.
    let locked = runtime
        .block_on(Session::open(source, RunId(1), &hands::gate(), store))
        .map_err(source_error)?;
    let seq = locked
        .items()
        .map_err(source_error)?
        .last()
        .ok_or_else(|| Failure::new(Exit::Session, "empty session"))?
        .seq;
    runtime
        .block_on(sessions.fork(locked.key(), seq, to))
        .map_err(|error| match error {
            StoreError::Unsure(reason) => Failure(Exit::Failed, reason),
            other => failure(other),
        })?;
    Ok(())
}

/// Read attempts in journal order without acquiring a writer or repairing a tail.
///
/// # Errors
/// Returns a failure if the journal cannot be read or validated.
pub fn receipts(dir: &Path, session: &str) -> Result<Vec<CacheReceipt>, Failure> {
    Ok(Sessions::at(dir)
        .entries(&key(session))
        .map_err(failure)?
        .items
        .into_iter()
        .filter_map(|item| match item.event {
            Entry::Used(receipt) => Some((Some((item.seq, item.run)), *receipt)),
            _ => None,
        })
        .collect())
}
