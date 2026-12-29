// SPDX-License-Identifier: AGPL-3.0-only
//! Which tool calls stay in the working folder and which ones cross its edge.
//! A gate can let the first kind run and ask the person once for the second.
//!
//! The check reads a call. It cannot see what a program does once it runs, so
//! a build script or a test can still reach further than its command says. Use
//! a sandbox where that matters.
use crate::hands::worker_tool;
use psyche_tools::catalog::{self, Action};
use psyche_types::{Call, Kind};
use std::io;
use std::path::{Component, Path, PathBuf};

mod shell;

/// Why a call needs the person.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Crossing {
    /// It names a place outside the folder or changes the computer itself.
    Outside,
    /// It sends something to another machine or service.
    Outward,
    /// It removes the repository, its history or a broad set of files.
    Destructive,
    /// The command cannot be read well enough to tell.
    Unclear,
}

/// One working folder.
#[derive(Clone, Debug)]
pub struct Workspace {
    root: PathBuf,
    /// Engine actions that only save the person's own words on this computer.
    local: Vec<String>,
}

impl Workspace {
    /// # Errors
    ///
    /// Fails if the folder does not exist.
    pub fn at(folder: &Path) -> io::Result<Self> {
        Ok(Self {
            root: folder.canonicalize()?,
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

    /// `None` if the call stays in the folder. Tools the worker does not own
    /// keep their own approval, except reads, delegation and the actions named
    /// in [`Self::with_local`]. A child's calls are judged one by one.
    #[must_use]
    pub fn crossing(&self, call: &Call) -> Option<Crossing> {
        if !worker_tool(&call.tool) {
            let asks = call.act.kind == Kind::Outward && !self.local.contains(&call.tool);
            return asks.then_some(Crossing::Unclear);
        }
        // The worker refuses the same arguments before it does anything.
        let action = catalog::parse(&call.tool, &call.args).ok()?;
        match action {
            Action::Shell { command, .. } => shell::crossing(self, &command),
            // A lookup is a read. It carries no login and changes nothing.
            Action::WebFetch { .. } | Action::WebSearch { .. } => None,
            Action::Read { path, .. }
            | Action::Find { path, .. }
            | Action::Grep { path, .. }
            | Action::Ls { path } => self.leaves(&path).then_some(Crossing::Outside),
            Action::Write { path, .. } | Action::Edit { path, .. } => {
                if self.leaves(&path) {
                    Some(Crossing::Outside)
                } else {
                    self.repository(&self.root, &path)
                        .then_some(Crossing::Destructive)
                }
            }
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

    fn leaves(&self, path: &str) -> bool {
        !self.contains(&self.root, Path::new(path))
    }

    /// Whether `path`, seen from `from`, ends up in the folder. Links count
    /// as the place they lead to, and a link that leads nowhere as outside.
    fn contains(&self, from: &Path, path: &Path) -> bool {
        resolve(from, path).is_some_and(|path| path.starts_with(&self.root))
    }

    /// The repository's own records, or a folder that holds all of them.
    fn repository(&self, from: &Path, path: &str) -> bool {
        resolve(from, Path::new(path)).is_some_and(|path| self.root.starts_with(&path))
            || self.records(from, path)
    }

    fn records(&self, from: &Path, path: &str) -> bool {
        resolve(from, Path::new(path)).is_some_and(|path| {
            path.strip_prefix(&self.root)
                .is_ok_and(|rest| rest.iter().any(|part| part == ".git"))
        })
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
