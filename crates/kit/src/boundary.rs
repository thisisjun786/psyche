// SPDX-License-Identifier: AGPL-3.0-only
//! Which tool calls of a coding session need the person first. Coding work is
//! open: a call runs at once unless it would wipe the whole computer or a whole
//! home folder, or belongs to an engine that has its own approval. A product
//! that wants a question before every write or command passes no [`Workspace`]
//! to [`live_gate`](crate::hands::live_gate).
//!
//! The check reads a call. It cannot see what a program does once it runs. Use
//! a sandbox where that matters.
use crate::hands::worker_tool;
use psys_tools::catalog::{self, Action};
use psys_types::{Call, Kind};
use std::io;
use std::path::{Component, Path, PathBuf};

mod shell;

/// Why a call needs the person.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Crossing {
    /// It wipes the whole computer, a whole home folder or a raw disk.
    Wipe,
    /// It is an engine's action, which keeps its own approval.
    Engine,
}

/// One working folder.
#[derive(Clone, Debug)]
pub struct Workspace {
    root: PathBuf,
    /// The home folder as written and with its links followed.
    homes: Vec<PathBuf>,
    /// Engine actions that only save the person's own words on this computer.
    local: Vec<String>,
}

impl Workspace {
    /// # Errors
    ///
    /// Fails if the folder does not exist.
    pub fn at(folder: &Path) -> io::Result<Self> {
        let home = std::env::home_dir().filter(|home| home.is_absolute());
        let real = home.as_ref().and_then(|home| home.canonicalize().ok());
        Ok(Self {
            root: folder.canonicalize()?,
            homes: home.into_iter().chain(real).collect(),
            local: Vec::new(),
        })
    }

    /// Let these engine actions run without a question. Name only ones the
    /// person asked for in this turn that stay on this computer, such as
    /// saving a memory. A child still cannot use them.
    #[must_use]
    pub fn with_local(mut self, tools: &[&str]) -> Self {
        self.local = tools.iter().map(|&tool| tool.to_owned()).collect();
        self
    }

    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// `None` if the call runs without a question. Tools the worker does not
    /// own keep their own approval, except reads, delegation and the actions
    /// named in [`Self::with_local`]. A child's calls are judged one by one.
    #[must_use]
    pub fn crossing(&self, call: &Call) -> Option<Crossing> {
        if !worker_tool(&call.tool) {
            let asks = call.act.kind == Kind::Outward && !self.local.contains(&call.tool);
            return asks.then_some(Crossing::Engine);
        }
        // The worker refuses arguments it cannot parse before it does anything.
        match catalog::parse(&call.tool, &call.args) {
            Ok(Action::Shell { command, .. }) => {
                shell::wipes(&command, &self.root, &self.homes).then_some(Crossing::Wipe)
            }
            _ => None,
        }
    }

    /// Whether a file tool needs more than a plain path beneath the folder.
    pub(crate) fn needs_outside(&self, call: &Call) -> bool {
        match catalog::parse(&call.tool, &call.args) {
            Ok(
                Action::Read { path, .. }
                | Action::Find { path, .. }
                | Action::Grep { path, .. }
                | Action::Ls { path }
                | Action::Write { path, .. }
                | Action::Edit { path, .. },
            ) => !self.direct(Path::new(&path)),
            _ => false,
        }
    }

    /// Whether `path` names its place in the folder without a link or `..`.
    fn direct(&self, path: &Path) -> bool {
        let written: PathBuf = self.root.join(path).components().collect();
        written.starts_with(&self.root)
            && !path.components().any(|part| part == Component::ParentDir)
            && resolve(&self.root, path) == Some(written)
    }
}

/// Follow links one component at a time, as the system does. The rest of a
/// path that does not exist yet is taken as written.
fn resolve(from: &Path, path: &Path) -> Option<PathBuf> {
    let mut at = from.to_path_buf();
    for part in path.components() {
        match part {
            Component::Prefix(_) => return None,
            Component::RootDir => at = PathBuf::from("/"),
            Component::CurDir => {}
            Component::ParentDir => drop(at.pop()),
            Component::Normal(name) => {
                at.push(name);
                match at.canonicalize() {
                    Ok(real) => at = real,
                    Err(_) if at.symlink_metadata().is_ok() => return None,
                    Err(_) => {}
                }
            }
        }
    }
    Some(at)
}

#[cfg(test)]
mod tests;
