// SPDX-License-Identifier: AGPL-3.0-only
//! Bind the CLI's session tools to the worker installed beside `psyche`.
use crate::{cli::Exit, program::Failure};
use psys_kit::hands::Unbound;
use psys_kit::tool_help::Rare;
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

/// The tools that most conversations never use. A new session opens with these
/// lines and reads the rest with `tool_help`. The ones that nearly every piece
/// of work uses, and those of an engine or a connected program, open in full.
pub(crate) fn rare() -> Vec<Rare> {
    [
        (
            psys_runtime::delegate_tool(),
            "Give a named child a task, such as a search, an isolated fix or a review, and get its \
             summary back. It cannot delegate or ask for approval. Pass the session of a finished \
             child as resume to follow up with it. With background you keep working meanwhile.",
        ),
        (
            psys_kit::work_list::tool(),
            "Track the parts of a request that takes several separate steps, while you do them. \
             Each call replaces the whole list. Update it when a part is checked and before your \
             final answer.",
        ),
        (
            psys_kit::look_back::tool(),
            "Find with query, or read with seq, the exact text of earlier parts of this \
             conversation that a summary replaced, and of tool results that were shortened.",
        ),
        (
            psys_kit::look_back::delete::tool(),
            "Delete messages and tool results for good when the person asks you to forget or remove \
             something they said. First find them, then delete by session and seq only what belongs \
             to the request.",
        ),
        (
            crate::directory::tool(),
            "Find which accounts belong to one person, team or organization, or propose a link \
             when there is evidence for it. The person confirms it.",
        ),
        (
            psys_kit::provider_auth::tool(),
            "Show with status which AI providers the person is signed in to. Change that only when \
             the person asks. Never ask for or accept a password, key or token.",
        ),
        (
            crate::guide::manual().tool(),
            "Look up how Psyche, the program you run in, works before you state its commands, \
             settings or limits, or help to set it up. Start with search.",
        ),
        (
            psys_kit::scenario::tool(),
            "Make something the person wants done again and again, and run it without them. Call \
             list first. Show the person what try found before you turn it on.",
        ),
        (
            psys_kit::space::tool(),
            "When the person asks for it, open a space that works beside the conversation: a \
             watch over this folder, a review by several members, a what-if, a workshop or a \
             story. Also list, show, stop or forget the open ones.",
        ),
    ]
    .map(|(tool, brief)| Rare { tool, brief })
    .into()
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
