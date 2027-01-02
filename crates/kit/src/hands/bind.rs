// SPDX-License-Identifier: AGPL-3.0-only
//! Bind a session's tools to the installed worker.
use crate::boundary::Workspace;
use crate::slots::Slot;
use psys_outlets::{BoxFuture, Relevance, receipt::Receipts};
use psys_session_journal::Begun;
use psys_session_journal::tools::{Effect, Gone, Identity, Pending, Reopened, Survivors, Tools};
use psys_tools::{Access, Hands, Kept, StencilSearch, outbound::Outbound};
use psys_types::SessionKey;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};

/// The invocation's access. A saved session records only its opening tools.
pub fn access(full: bool) -> Access {
    if full { Access::Full } else { Access::Confined }
}

pub fn tools(access: Access) -> Vec<psys_types::Tool> {
    let mut tools = psys_tools::tools_for(access);
    tools.push(psys_runtime::delegate_tool());
    tools.extend(psys_runtime::task_tools());
    tools
}

/// The tools of a session bound with [`workspace_hands`]. File tools reach any
/// path and the shell is an ordinary one.
#[must_use]
pub fn workspace_tools() -> Vec<psys_types::Tool> {
    let mut tools = tools(Access::Full);
    let shell = psys_tools::tools_for(Access::Session)
        .into_iter()
        .find(|tool| tool.name == "shell");
    for tool in &mut tools {
        if let Some(shell) = shell.as_ref().filter(|shell| shell.name == tool.name) {
            tool.clone_from(shell);
        }
    }
    tools
}

/// Why the tools of a session cannot be bound.
#[derive(Debug)]
pub enum Unbound {
    /// No worker program at the given path.
    Missing,
    NotExecutable,
    /// The working folder lies in the folder that holds the journals.
    Exposed,
    Io(io::Error),
}

impl From<io::Error> for Unbound {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Bind the authenticated session to the worker program at `worker`.
///
/// The folder may hold the worker, this program, the journals in `dir` and the
/// `private` files and folders of the host. The tools then cannot change those
/// files, and cannot read or change what is in those folders.
///
/// # Errors
///
/// Fails if the worker is unavailable or the folder lies in `dir`.
pub fn hands(
    key: SessionKey,
    folder: &str,
    dir: &Path,
    worker: &Path,
    private: &[PathBuf],
    access: Access,
) -> Result<Arc<dyn Tools>, Unbound> {
    let root = Path::new(folder).canonicalize()?;
    let kept = kept(&root, dir, worker, private)?;
    let worker = checked_worker(worker, &root, dir)?;
    let hands = Hands::new(key, root, worker).with_kept(kept);
    Ok(Arc::new(bound(hands, access)))
}

/// Bind a session whose gate got the same `workspace`. Commands run in an
/// ordinary shell and file tools take any path. What [`hands`] keeps out of
/// reach stays so.
///
/// # Errors
///
/// As for [`hands`].
pub fn workspace_hands(
    key: SessionKey,
    workspace: Workspace,
    dir: &Path,
    worker: &Path,
    private: &[PathBuf],
) -> Result<Arc<dyn Tools>, Unbound> {
    let root = workspace.root().to_owned();
    let kept = kept(&root, dir, worker, private)?;
    let worker = checked_worker(worker, &root, dir)?;
    Ok(Arc::new(Coding::new(|| {
        Hands::new(key.clone(), root.clone(), worker.clone()).with_kept(kept.clone())
    })))
}

/// Bind a session that works in a job's [`Slot`]. It has the tools of
/// [`workspace_hands`], and whatever they start ends with the slot. The default
/// `outbound` leaves the network as it is.
///
/// # Errors
///
/// As for [`hands`].
pub fn slot_hands(
    key: SessionKey,
    slot: &Slot,
    dir: &Path,
    worker: &Path,
    outbound: Arc<Outbound>,
) -> Result<Arc<dyn Tools>, Unbound> {
    let root = slot.work().canonicalize()?;
    let kept = kept(&root, dir, worker, &[])?;
    let worker = checked_worker(worker, &root, dir)?;
    Ok(Arc::new(Coding::new(|| {
        Hands::new(key.clone(), root.clone(), worker.clone())
            .with_kept(kept.clone())
            .with_environment(slot.environment())
            .with_outbound(outbound.clone())
    })))
}

/// The tools of coding work: files at any path and an ordinary shell whose
/// background jobs end with the command.
pub(crate) struct Coding {
    files: Hands,
    shell: Hands,
}

impl Coding {
    pub(crate) fn new(hands: impl Fn() -> Hands) -> Self {
        Self {
            files: bound(hands(), Access::Full),
            shell: bound(hands(), Access::Session),
        }
    }
}

impl Tools for Coding {
    fn launch(&self, begun: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>> {
        if begun.call().tool == "shell" {
            self.shell.launch(begun)
        } else {
            self.files.launch(begun)
        }
    }

    // A launched worker is known by its process, whatever it may reach.
    fn reopen<'a>(&'a self, identity: &'a Identity) -> BoxFuture<'a, Reopened> {
        self.shell.reopen(identity)
    }

    fn survivors<'a>(&'a self, identity: &'a Identity) -> BoxFuture<'a, Survivors> {
        self.shell.survivors(identity)
    }

    fn check<'a>(&'a self, gone: Gone<'a>) -> BoxFuture<'a, Effect> {
        self.shell.check(gone)
    }
}

/// What the web tools of this process may use besides the public web.
#[derive(Clone, Default)]
pub struct WebAccess {
    /// Asked before the public search.
    pub search: Option<StencilSearch>,
    /// Finds the lines of a long page that a call is about.
    pub relevance: Option<Arc<dyn Relevance>>,
    /// Where each request of a web search leaves its receipt.
    pub receipts: Option<Receipts>,
}

static WEB: RwLock<Option<WebAccess>> = RwLock::new(None);

/// Let all tools bound from now on use this. A host that never calls it gets
/// what the environment names, which is a search at most.
pub fn use_web(web: WebAccess) {
    *WEB.write().unwrap_or_else(PoisonError::into_inner) = Some(web);
}

fn web() -> WebAccess {
    let chosen = WEB.read().unwrap_or_else(PoisonError::into_inner).clone();
    chosen.unwrap_or_else(|| WebAccess {
        search: StencilSearch::from_env(),
        ..WebAccess::default()
    })
}

/// Give the tools exactly this access.
pub fn bound(hands: Hands, access: Access) -> Hands {
    let web = web();
    let hands = hands
        .with_search(std::env::var(psys_tools::SEARCH_URL).ok())
        .with_stencil(web.search)
        .with_relevance(web.relevance)
        .with_receipts(web.receipts);
    match access {
        Access::Confined => hands.with_confinement(true),
        Access::Session => hands.with_confinement(false),
        Access::Full => hands.with_full_access(),
    }
}

/// Resolve the worker again for each launch, so a replaced program is noticed.
///
/// # Errors
///
/// As for [`hands`].
pub fn checked_worker(worker: &Path, root: &Path, dir: &Path) -> Result<PathBuf, Unbound> {
    let worker = worker.canonicalize().map_err(|_| Unbound::Missing)?;
    let metadata = worker.metadata()?;
    if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
        return Err(Unbound::NotExecutable);
    }
    match dir.canonicalize() {
        Ok(dir) if root.starts_with(&dir) => Err(Unbound::Exposed),
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e.into()),
        // Before the first session there is no journal to protect.
        _ => Ok(worker),
    }
}

/// What the tools must leave alone when `root` holds any of it.
pub(crate) fn kept(
    root: &Path,
    dir: &Path,
    worker: &Path,
    private: &[PathBuf],
) -> Result<Kept, Unbound> {
    if !worker.exists() {
        return Err(Unbound::Missing);
    }
    // A private name that has not been created yet reserves the whole subtree.
    let (mut files, mut folders): (Vec<_>, Vec<_>) =
        private.iter().cloned().partition(|path| path.is_file());
    folders.push(dir.to_owned());
    files.push(worker.to_owned());
    // An update may have replaced this program while it runs.
    files.extend(std::env::current_exe().ok().filter(|path| path.exists()));
    Ok(Kept::around(root, &files, &folders)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_may_hold_the_worker_and_the_journals_but_not_lie_in_them() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let (worker, dir) = (home.join("bin/worker"), home.join("state/sessions"));
        for folder in ["bin", "state/sessions/one", "work"] {
            std::fs::create_dir_all(home.join(folder)).unwrap();
        }
        std::fs::write(&worker, "").unwrap();
        std::fs::set_permissions(&worker, std::fs::Permissions::from_mode(0o700)).unwrap();
        let bind = |folder: &str| {
            let folder = home.join(folder);
            let key = crate::fixture::key("parent");
            let whole = Workspace::at(&folder).unwrap();
            workspace_hands(key.clone(), whole, &dir, &worker, &[])?;
            hands(
                key,
                folder.to_str().unwrap(),
                &dir,
                &worker,
                &[],
                Access::Confined,
            )
        };
        for folder in ["", "bin", "state", "work"] {
            assert!(bind(folder).is_ok(), "{folder}");
        }
        for folder in ["state/sessions", "state/sessions/one"] {
            assert!(matches!(bind(folder), Err(Unbound::Exposed)), "{folder}");
        }
        let missing = checked_worker(&worker, home, &home.join("later/sessions"));
        assert!(missing.is_ok());
    }

    #[test]
    fn missing_private_paths_still_reserve_their_subtrees() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let worker = root.join("worker");
        std::fs::write(&worker, "").unwrap();
        std::os::unix::fs::symlink(".", root.join("alias")).unwrap();
        let private = [root.join("alias/future/home")];
        let kept = kept(&root, &root.join("sessions"), &worker, &private).unwrap();
        assert!(kept.folders().any(|path| path == root.join("future/home")));
        assert!(!root.join("future").exists());
    }

    #[test]
    fn workspace_tools_name_any_path_and_an_ordinary_shell() {
        let tools = workspace_tools();
        let about = |name: &str| tools.iter().find(|t| t.name == name).unwrap();
        assert!(about("read").schema.0.contains("Absolute path"));
        assert!(
            about("shell")
                .about
                .starts_with("Run an ordinary sh command")
        );
        assert_eq!(tools.len(), super::tools(Access::Confined).len());
    }
}
