// SPDX-License-Identifier: AGPL-3.0-only
//! Session directory shared by the local CLI and its live backend.
use crate::{
    cli::Exit,
    hands,
    listing::{CacheReceipt, Row},
    program::Failure,
};
use psys_outlets::store::StoreError;
use psys_record::{Session, Sessions};
use psys_types::{Entry, Owner, RunId, SessionKey};
use std::path::Path;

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
    let db = Sessions::at(dir);
    let rows = db.list(owner).map_err(failure)?;
    let mut hidden = std::collections::HashSet::new();
    let mut found = std::collections::HashMap::new();
    for info in &rows {
        if let Ok(entries) = db.entries(&info.key) {
            if parent(&entries.items).is_some() {
                hidden.insert(info.key.name.clone());
            }
            let folder = match entries.items.first().map(|item| &item.event) {
                Some(Entry::Opened(opening)) => Some(opening.grant.folder.clone()),
                _ => None,
            };
            let about = first_words(&entries.items, |seq| entries.withdrawn.contains(&seq));
            found.insert(info.key.name.clone(), (folder, about));
            // A start can survive even when the child journal is unreadable.
            for item in entries.items {
                if let Entry::ChildStarted(start) = item.event
                    && start.child.owner == info.key.owner
                {
                    hidden.insert(start.child.name);
                }
            }
        }
    }
    Ok(rows
        .into_iter()
        .filter(|info| !hidden.contains(&info.key.name))
        .map(|info| {
            let (folder, about) = found.remove(&info.key.name).unwrap_or_default();
            (info, folder, about)
        })
        .map(|(info, folder, about)| Row {
            id: info.key.name,
            folder,
            about,
            title: info.title,
            started: info.started.map_or(0, |at| at.0),
            last: info.last.map_or(0, |at| at.0),
            end: info.ended.unwrap_or_default(),
            damaged: info.damaged,
        })
        .collect())
}

/// The first line the person wrote and has not withdrawn.
fn first_words(items: &[psys_types::Item], withdrawn: impl Fn(u64) -> bool) -> Option<String> {
    const MAX: usize = 100;
    items.iter().find_map(|item| match &item.event {
        Entry::Words(message) if !withdrawn(item.seq) => message
            .text
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .map(|line| line.chars().take(MAX).collect()),
        _ => None,
    })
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
    let db = Sessions::at(dir);
    let mut children = Vec::new();
    let selected_keys = if let Some(name) = selected {
        let entries = db.entries(&session(owner, name)).map_err(failure)?;
        Some(
            entries
                .items
                .into_iter()
                .filter_map(|item| match item.event {
                    Entry::ChildStarted(start) => Some(start.child.name),
                    _ => None,
                })
                .collect::<std::collections::HashSet<_>>(),
        )
    } else {
        None
    };
    for info in db.list(owner).map_err(failure)? {
        if selected_keys
            .as_ref()
            .is_some_and(|keys| !keys.contains(&info.key.name))
        {
            continue;
        }
        let items = db.entries(&info.key).map_err(failure)?.items;
        if let Some(parent) = parent(&items)
            && parent.owner == info.key.owner
            && selected.is_none_or(|name| name == parent.name)
        {
            children.push(crate::listing::ChildUsage {
                parent: parent.name.clone(),
                session: info.key.name,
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
    let sessions = Sessions::at(dir);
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
    let items = Sessions::at(dir)
        .entries(&session(owner, name))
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
