// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Where a remembered line was said. The opening of its session records the
//! folder, so no memory needs a copy of it and older sessions have one too.
use psyche_cognition::mind::workspace::{Workspace, WorkspaceScope, Workspaces};
use psyche_outlets::BoxFuture;
use psyche_record::Sessions;
use psyche_types::{Owner, SessionKey, Unsure};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, PoisonError},
};

/// A session reads its own folder's memories, wherever it is resumed from.
pub(crate) fn scope(db: &Sessions, folder: &str) -> Option<WorkspaceScope> {
    let here = Workspace::from_id(folder)?;
    Some(WorkspaceScope::new(here, Arc::new(Folders::new(db))))
}

struct Folders {
    db: Sessions,
    /// The first entry of a journal never changes. Failures are not kept.
    known: Mutex<HashMap<SessionKey, Workspace>>,
}

/// The session that a line was first said in, also for a line in a fork.
fn session(owner: &Owner, line: &str) -> Option<SessionKey> {
    #[derive(serde::Deserialize)]
    struct Identity {
        product: String,
        person: String,
        agent: String,
        name: String,
    }
    let identity = line.strip_prefix("line/")?;
    let id: Identity = serde_json::Deserializer::from_str(identity)
        .into_iter()
        .next()?
        .ok()?;
    ([&*id.product, &id.person, &id.agent] == [owner.product(), owner.person(), owner.agent()])
        .then(|| crate::index::session(owner, &id.name))
}

impl Folders {
    fn new(db: &Sessions) -> Self {
        Self {
            db: db.clone(),
            known: Mutex::default(),
        }
    }

    fn folder(&self, owner: &Owner, line: &str) -> Option<Workspace> {
        let key = session(owner, line)?;
        let known = || self.known.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(folder) = known().get(&key) {
            return Some(folder.clone());
        }
        // An unreadable session has no known folder. Its lines stay hidden.
        let folder = Workspace::from_id(self.db.folder(&key).ok()??)?;
        known().insert(key, folder.clone());
        Some(folder)
    }
}

impl Workspaces for Folders {
    fn of<'a>(
        &'a self,
        owner: &'a Owner,
        lines: &'a [String],
    ) -> BoxFuture<'a, Result<Vec<Option<Workspace>>, Unsure>> {
        Box::pin(async move { Ok(lines.iter().map(|line| self.folder(owner, line)).collect()) })
    }
}

#[cfg(test)]
mod tests;
