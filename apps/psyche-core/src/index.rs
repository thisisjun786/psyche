// SPDX-License-Identifier: AGPL-3.0-only
//! Session directory shared by the local CLI and its live backend.
use crate::{
    cli::Exit,
    hands,
    listing::{CacheReceipt, Row},
    program::Failure,
};
use psys_outlets::store::StoreError;
use psys_session_journal::Session;
use psys_types::{Entry, Owner, RunId, SessionKey};
use std::{collections::HashSet, path::Path};

/// Test fixture for the original journal namespace.
#[cfg(test)]
#[must_use]
pub fn owner() -> Owner {
    Owner::new("psyche", "local", "core").expect("all three fixed owner names are nonblank")
}

#[cfg(test)]
#[must_use]
pub fn key(name: &str) -> SessionKey {
    session(&owner(), name)
}

pub fn session(owner: &Owner, name: &str) -> SessionKey {
    SessionKey {
        owner: owner.clone(),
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
pub fn list(owner: &Owner, dir: &Path) -> Result<Vec<Row>, Failure> {
    crate::recovery_sessions::ready(dir)?;
    let rows = crate::journals::of(dir)?.overview(owner).map_err(failure)?;
    Ok(rows
        .into_iter()
        .map(|row| Row {
            id: row.info.key.name,
            folder: row.folder,
            about: row.about,
            title: row.info.title,
            started: row.info.started.map_or(0, |at| at.0),
            last: row.info.last.map_or(0, |at| at.0),
            end: row.info.ended.unwrap_or_default(),
            damaged: row.info.damaged,
        })
        .collect())
}

pub(crate) fn parent(items: &[psys_types::Item]) -> Option<&SessionKey> {
    match &items.first()?.event {
        Entry::Opened(opening) => Some(&opening.parent.as_ref()?.parent),
        _ => None,
    }
}

pub(crate) fn children(
    owner: &Owner,
    dir: &Path,
    selected: Option<&str>,
) -> Result<Vec<crate::listing::ChildUsage>, Failure> {
    crate::recovery_sessions::ready(dir)?;
    let db = crate::journals::of(dir)?;
    let keys = db.keys(owner).map_err(failure)?;
    if let Some(name) = selected
        && !keys.iter().any(|key| key.name == name)
    {
        let why = format!("session not found: {name}. List the IDs with psyche sessions");
        return Err(Failure::new(Exit::Session, why));
    }
    // Usage and family ties are never withdrawn, so no other session matters.
    let items = |key: &SessionKey| db.current(key).map(|all| all.items).map_err(failure);
    let started: Option<HashSet<_>> = match selected {
        Some(name) => Some(
            items(&session(owner, name))?
                .into_iter()
                .filter_map(|item| match item.event {
                    Entry::ChildStarted(start) => Some(start.child.name),
                    _ => None,
                })
                .collect(),
        ),
        None => None,
    };
    let mut children = Vec::new();
    for key in keys {
        if started
            .as_ref()
            .is_some_and(|names| !names.contains(&key.name))
        {
            continue;
        }
        let items = items(&key)?;
        if let Some(parent) = parent(&items)
            && parent.owner == key.owner
            && selected.is_none_or(|name| name == parent.name)
        {
            children.push(crate::listing::ChildUsage {
                parent: parent.name.clone(),
                session: key.name,
                receipts: usage(items),
            });
        }
    }
    Ok(children)
}

/// Fork through the last typed entry while holding the source writer lock.
///
/// # Errors
/// Fails on an unavailable or unsettled source or an occupied destination.
pub fn fork(owner: &Owner, dir: &Path, from: &str, to: &str) -> Result<(), Failure> {
    crate::recovery_sessions::ready(dir)?;
    let sessions = crate::journals::of(dir)?;
    let source = session(owner, from);
    let store = sessions
        .resume(&source)
        .map_err(|e| Failure(Exit::Session, e.to_string()))?;
    let source_error = |error| Failure(Exit::Session, failure(error).1);
    let runtime = tokio::runtime::Builder::new_current_thread().build()?;
    // Opening requires a run ID. No events are appended to the source.
    let locked = runtime
        .block_on(Session::open(source, RunId(1), &hands::gate(), store))
        .map_err(source_error)?;
    let items = locked.items().map_err(source_error)?;
    if parent(items).is_some() {
        return Err(Failure::new(Exit::Session, "fork the parent session"));
    }
    let seq = items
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
pub fn receipts(owner: &Owner, dir: &Path, name: &str) -> Result<Vec<CacheReceipt>, Failure> {
    crate::recovery_sessions::ready(dir)?;
    let items = crate::journals::of(dir)?
        .current(&session(owner, name))
        .map_err(failure)?
        .items;
    if parent(&items).is_some() {
        return Err(Failure::new(Exit::Session, "select the parent session"));
    }
    Ok(usage(items))
}

fn usage(items: Vec<psys_types::Item>) -> Vec<CacheReceipt> {
    items
        .into_iter()
        .filter_map(|item| match item.event {
            Entry::Used(receipt) => Some((Some((item.seq, item.run)), *receipt)),
            _ => None,
        })
        .collect()
}
