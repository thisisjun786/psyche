// SPDX-License-Identifier: AGPL-3.0-only
//! Bind the CLI's session tools to the worker installed beside `psyche`.
use crate::{cli::Exit, program::Failure};
use psys_kit::hands::Unbound;
pub(crate) use psys_kit::{
    boundary::Workspace,
    hands::{classify, external_gate, gate, reversible, worker_tool},
};
use psys_runtime::ChildHands;
use psys_session_journal::tools::Tools;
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

/// The session's tools with the ones that this process answers itself.
pub(crate) fn tools(access: Access) -> Vec<Tool> {
    let mut tools = psys_kit::hands::tools(access);
    tools.extend(own());
    tools
}

/// The list of open work, the originals behind a summary, their deletion, the
/// directory of people and the person's sign-ins.
fn own() -> [Tool; 5] {
    [
        psys_kit::work_list::tool(),
        psys_kit::look_back::tool(),
        psys_kit::look_back::delete::tool(),
        crate::directory::tool(),
        psys_kit::provider_auth::tool(),
    ]
}

impl Reach {
    pub fn tools(self) -> Vec<Tool> {
        match self {
            Self::Confined => tools(Access::Confined),
            Self::Workspace => {
                let mut tools = psys_kit::hands::workspace_tools();
                tools.extend(own());
                tools
            }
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

/// What a home folder holds besides the sessions of this run: every journal,
/// sign-in and database of Psyche, and the programs installed beside this one.
fn private() -> io::Result<Vec<PathBuf>> {
    let program = std::env::current_exe()?;
    let programs = ["psyche", "psyche-terminal", "psys"].map(|name| program.with_file_name(name));
    // Only installed executables need a read-only mount. A missing optional
    // binary must not prevent Linux from covering the whole data folder.
    Ok(programs
        .into_iter()
        .filter(|program| program.is_file())
        .chain(crate::config::home())
        .collect())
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
            "the working folder is inside Psyche's own sessions directory, choose another one"
        }
        Unbound::Io(error) => return error.into(),
    };
    Failure::new(Exit::Config, why)
}

/// Look for what would stop [`hands`] before the sessions folder exists.
pub(crate) fn check(folder: &Path, dir: &Path) -> Result<(), Failure> {
    psys_kit::hands::checked_worker(&worker()?, &folder.canonicalize()?, dir)
        .map(drop)
        .map_err(unbound)
}

/// # Errors
///
/// Fails if the worker is unavailable or the folder lies in the sessions
/// directory.
pub(crate) fn hands(
    key: SessionKey,
    folder: &str,
    dir: &Path,
    reach: Reach,
) -> Result<Arc<dyn Tools>, Failure> {
    use psys_kit::hands;
    let worker = worker()?;
    let private = private()?;
    match reach {
        Reach::Confined => hands::hands(key, folder, dir, &worker, &private, Access::Confined),
        Reach::Full => hands::hands(key, folder, dir, &worker, &private, Access::Full),
        Reach::Workspace => {
            let workspace = Workspace::at(Path::new(folder))?;
            hands::workspace_hands(key, workspace, dir, &worker, &private)
        }
    }
    .map_err(unbound)
}

/// Run the model's programs, unless the person turned them off since.
pub(crate) fn code_mode(parts: &mut psys_runtime::Parts) -> Result<(), Failure> {
    use psys_kit::code_mode;
    if code_mode::wanted(true).map_err(|cause| Failure::new(Exit::Config, cause))? {
        code_mode::enable(parts, &worker()?).map_err(unbound)?;
    }
    Ok(())
}

/// Let children of a door that checks work in a disposable copy.
pub(crate) fn copying(
    plain: Arc<ChildHands>,
    dir: &Path,
    reach: Reach,
    copies: psys_kit::copies::Copies,
) -> Result<Arc<ChildHands>, Failure> {
    Ok(psys_kit::children::copying(
        plain,
        dir,
        &worker()?,
        &private()?,
        reach.child(),
        copies,
    )?)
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
        &private()?,
        reach.child(),
    )?)
}
