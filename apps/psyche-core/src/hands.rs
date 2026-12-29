// SPDX-License-Identifier: AGPL-3.0-only
//! Bind the CLI's session tools to the worker installed beside `psyche`.
use crate::{cli::Exit, program::Failure};
use psys_kit::hands::Unbound;
pub(crate) use psys_kit::{
    boundary::Workspace,
    hands::{classify, gate, live_gate, reversible, tools, worker_tool},
};
use psys_record::tools::Tools;
use psys_runtime::ChildHands;
use psys_tools::Access;
use psys_types::{ChildGrant, SessionKey, Tool};
use std::{
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

/// How far the tools of this invocation go. A saved session records only the
/// tools it opened with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reach {
    /// The session folder and a sandboxed shell.
    Confined,
    /// The session folder and an ordinary shell. A call that the person
    /// approved can go further.
    Workspace,
    /// Everything the host account can do.
    Full,
}

impl Reach {
    pub fn tools(self) -> Vec<Tool> {
        match self {
            Self::Confined => tools(Access::Confined),
            Self::Workspace => psys_kit::hands::workspace_tools(),
            Self::Full => tools(Access::Full),
        }
    }

    /// A child cannot ask, so nothing takes it out of its folder.
    fn child(self) -> Access {
        match self {
            Self::Confined => Access::Confined,
            Self::Workspace => Access::Session,
            Self::Full => Access::Full,
        }
    }
}

fn worker() -> io::Result<PathBuf> {
    Ok(std::env::current_exe()?.with_file_name("psyche-worker"))
}

fn unbound(cause: Unbound) -> Failure {
    let why = match cause {
        Unbound::Missing => {
            concat!(
                "install psyche-worker beside psyche with cargo install --locked psys-tools@",
                env!("CARGO_PKG_VERSION"),
                ", or from a checkout with --path crates/tools"
            )
        }
        Unbound::NotExecutable => "psyche-worker must be executable",
        Unbound::Exposed => {
            "keep psyche-worker and the sessions directory outside the working folder"
        }
        Unbound::Io(error) => return error.into(),
    };
    Failure::new(Exit::Config, why)
}

/// Look for what would stop [`hands`] before the sessions folder exists.
pub(crate) fn check(folder: &Path, dir: &Path) -> Result<(), Failure> {
    let dir = std::path::absolute(dir)?;
    let existing = dir.ancestors().find(|path| path.exists()).unwrap_or(&dir);
    psys_kit::hands::checked_worker(&worker()?, &folder.canonicalize()?, existing)
        .map(drop)
        .map_err(unbound)
}

/// # Errors
///
/// Fails if the worker is unavailable or the tools could access their own
/// executable or journal through the working folder.
pub(crate) fn hands(
    key: SessionKey,
    folder: &str,
    dir: &Path,
    reach: Reach,
) -> Result<Arc<dyn Tools>, Failure> {
    use psys_kit::hands;
    let worker = worker()?;
    match reach {
        Reach::Confined => hands::hands(key, folder, dir, &worker, Access::Confined),
        Reach::Full => hands::hands(key, folder, dir, &worker, Access::Full),
        Reach::Workspace => {
            hands::workspace_hands(key, Workspace::at(Path::new(folder))?, dir, &worker)
        }
    }
    .map_err(unbound)
}

pub(crate) fn children(
    parent: &ChildGrant,
    dir: &Path,
    reach: Reach,
) -> Result<Arc<ChildHands>, Failure> {
    Ok(psys_kit::children::factory(
        parent,
        dir,
        &worker()?,
        reach.child(),
    )?)
}
