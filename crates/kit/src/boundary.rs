// SPDX-License-Identifier: AGPL-3.0-only
//! Which tool calls of an open session need the person first. A call runs at
//! once unless it would wipe the whole computer or a whole home folder, or the
//! product named its tool for approval, or it agrees to a delivery of a
//! [`scenario`](crate::scenario) in the person's name. A product that wants a question before
//! every write or command passes no [`Workspace`] to
//! [`live_gate`](crate::hands::live_gate).
//!
//! The check reads a call. It cannot see what a program does once it runs. Use
//! a sandbox where that matters.
use crate::hands::{agreement, worker_tool};
use psys_outlets::catalog::{self, Action};
use psys_types::{Call, Kind};
use std::io;
use std::path::{Path, PathBuf};

mod shell;

/// Why a call needs the person.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Crossing {
    /// It wipes the whole computer, a whole home folder or a raw disk.
    Wipe,
    /// The product asks before every outward call of this tool, or the call agrees to something
    /// in the person's name.
    Named,
}

/// One working folder.
#[derive(Clone, Debug)]
pub struct Workspace {
    root: PathBuf,
    /// The home folder as written and with its links followed.
    homes: Vec<PathBuf>,
    /// Tools whose outward calls the product wants to approve.
    asking: Vec<String>,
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
            asking: Vec::new(),
        })
    }

    /// Ask before each outward call of these tools, such as a companion's
    /// messages or payments. An external tool goes by its own name. Nothing is
    /// named by default.
    #[must_use]
    pub fn with_asking(mut self, tools: &[&str]) -> Self {
        self.asking = tools.iter().map(|&tool| tool.to_owned()).collect();
        self
    }

    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// `None` if the call runs without a question, which also holds for external
    /// tools. A child's calls are judged one by one.
    #[must_use]
    pub fn crossing(&self, call: &Call) -> Option<Crossing> {
        let named = crate::external::named(&call.tool, &call.args);
        if call.act.kind == Kind::Outward
            && (self.asking.iter()).any(|tool| *tool == call.tool || *tool == named)
        {
            return Some(Crossing::Named);
        }
        if !worker_tool(&call.tool) {
            // An agreement in the person's name is theirs to give.
            return agreement(&call.tool, &call.args).then_some(Crossing::Named);
        }
        // The worker refuses arguments it cannot parse before it does anything.
        match catalog::parse(&call.tool, &call.args) {
            Ok(Action::Shell { command, .. }) => {
                shell::wipes(&command, &self.root, &self.homes).then_some(Crossing::Wipe)
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod properties;
#[cfg(test)]
mod tests;
