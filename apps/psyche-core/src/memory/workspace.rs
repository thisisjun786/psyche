// SPDX-License-Identifier: AGPL-3.0-only
//! Which project a remembered line was said in. The opening of its session
//! records it, so no memory needs a copy. Older sessions, and those outside of a
//! repository, recorded the folder alone.
use psys_cognition::mind::{
    external::Originals,
    workspace::{Workspace, WorkspaceScope, Workspaces},
};
use psys_kit::project;
use psys_outlets::BoxFuture;
use psys_session_journal::Sessions;
use psys_types::{Owner, SessionKey, Unsure};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, PoisonError},
};

/// Where documents belong that every project of this installation shares. No project has this
/// name, see [`project::id`].
pub(crate) const SHARED: &str = "shared";

/// A session reads its own project's memories, wherever it is resumed from. What comes from
/// `originals` outside of every conversation says itself where it belongs.
pub(crate) fn scope(
    db: &Sessions,
    folder: &str,
    originals: Option<Arc<Originals>>,
) -> Option<WorkspaceScope> {
    let here = workspace(folder)?;
    let folders = Folders {
        originals,
        here: Some(here.clone()),
        ..Folders::new(db)
    };
    Some(WorkspaceScope::new(here, Arc::new(folders)))
}

/// The project of a session as it was when the session opened. The folder may be a
/// worktree that is gone by now, and then it no longer tells.
fn recorded(db: &Sessions, key: &SessionKey) -> Option<Workspace> {
    match db.project(key).ok()? {
        Some(project) => Workspace::from_id(project),
        None => workspace(&db.folder(key).ok()??),
    }
}

/// The name that rules and open questions use for the same project.
fn workspace(folder: &str) -> Option<Workspace> {
    (!folder.trim().is_empty())
        .then(|| Workspace::from_id(project::id(folder)))
        .flatten()
}

struct Folders {
    db: Sessions,
    originals: Option<Arc<Originals>>,
    /// Who asks, and so where the shared documents are.
    here: Option<Workspace>,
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
            originals: None,
            here: None,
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
        let folder = recorded(&self.db, &key)?;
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
        Box::pin(async move {
            let mut all = Vec::with_capacity(lines.len());
            for line in lines {
                let known = self.folder(owner, line);
                all.push(match (known, &self.originals) {
                    (None, Some(originals)) => {
                        let named = originals.workspace(owner, line).await?;
                        match named {
                            Some(shared) if shared == SHARED => self.here.clone(),
                            named => named.and_then(Workspace::from_id),
                        }
                    }
                    (known, _) => known,
                });
            }
            Ok(all)
        })
    }
}

#[cfg(test)]
mod tests;
