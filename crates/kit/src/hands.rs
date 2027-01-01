// SPDX-License-Identifier: AGPL-3.0-only
//! Bind a session's tools to the installed worker and permission policy.
use crate::boundary::Workspace;
use crate::external::{self, ReadOnly};
use crate::slots::Slot;
use psys_outlets::envelope::{self, Place, Reach};
use psys_outlets::{BoxFuture, Relevance};
use psys_permission::{Gate, Rules};
use psys_runtime::{Reason, WorkerMode, WorkerSpec};
use psys_session_journal::Begun;
use psys_session_journal::tools::{Effect, Gone, Identity, Pending, Reopened, Survivors, Tools};
use psys_tools::{Access, Hands, Kept, StencilSearch, catalog, outbound::Outbound};
use psys_types::{Call, Kind, SessionKey};
use std::collections::BTreeSet;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Mutex, PoisonError, RwLock,
    atomic::{AtomicBool, Ordering},
};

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

/// Looks up which accounts are one person, team or organization, and proposes
/// links between them. The core serves it.
pub const DIRECTORY: &str = "directory";

/// Use the same read set as the worker when recording model proposals. Ending
/// the session's own background work counts as a read, so plan mode allows it.
#[must_use]
pub fn classify(name: &str) -> Kind {
    if name == "delegate" || name == psys_runtime::CODE_TOOL {
        Kind::Child
    } else if catalog::is_read(name)
        || matches!(
            name,
            crate::contexts::OPEN
                | crate::external::FIND
                // It only proposes. The person links outside of it.
                | DIRECTORY
                | crate::guide::GUIDE
                | crate::look_back::LOOK_BACK
                // The conversation asked for it, and a repeat changes nothing.
                | crate::look_back::delete::DELETE_MESSAGES
                | crate::originals::TOOL
                | crate::persona::PERSONA
                | crate::status::STATUS
                | crate::work_list::LIST
                | psys_runtime::TASK_OUTPUT
                | psys_runtime::TASK_STOP
        )
    {
        Kind::Read
    } else {
        Kind::Outward
    }
}

/// The kind of one call. [`provider_auth`](crate::provider_auth),
/// [`forge`](crate::forge) and [`browser`](crate::browser) read and act, so their arguments decide. By name
/// alone they act.
#[must_use]
pub fn classify_call(name: &str, args: &str) -> Kind {
    match name {
        crate::provider_auth::TOOL => crate::provider_auth::kind(args),
        crate::forge::TOOL => crate::forge::kind(args),
        crate::browser::TOOL => crate::browser::kind(args),
        _ => classify(name),
    }
}

/// Whether swapping each pair of this `edit` gives an inverse the worker could
/// accept, judged without reading the file. Any other tool counts as
/// irreversible, and so does a retry that may have already run.
#[must_use]
pub fn reversible(call: &Call, reason: Reason) -> bool {
    if reason != Reason::Permission || call.tool != "edit" {
        return false;
    }
    let Ok(catalog::Action::Edit { edits, .. }) = catalog::parse(&call.tool, &call.args) else {
        return false;
    };
    // The inverse must match each new text exactly once. A deletion leaves
    // nothing to match, and a text found in another one matches twice.
    // Bound the pairwise search because the model chooses the number of edits.
    edits.len() <= 100
        && edits.iter().enumerate().all(|(i, edit)| {
            !edit.new_text.is_empty()
                && edits
                    .iter()
                    .enumerate()
                    .all(|(j, other)| i == j || !other.new_text.contains(&edit.new_text))
        })
}

/// Whether the session only plans. The host keeps a clone and may switch it
/// between runs. While it is on, the gate allows nothing but reads, also in
/// child sessions and for tools that `allow` names. A child that asks for no
/// change may start, since its own calls meet the same gate.
///
/// With [`PlanMode::probe`] the session itself still only reads. A child may
/// run commands and change files if it works in a [disposable copy](crate::copies).
#[derive(Clone, Default)]
pub struct PlanMode(Arc<Limit>);

#[derive(Default)]
struct Limit {
    on: AtomicBool,
    probe: AtomicBool,
    /// The children whose tools are bound to a copy.
    copied: Mutex<BTreeSet<String>>,
}

impl PlanMode {
    #[must_use]
    pub fn new(on: bool) -> Self {
        let mode = Self::default();
        mode.set(on);
        mode
    }

    #[must_use]
    pub fn on(&self) -> bool {
        self.0.on.load(Ordering::Acquire)
    }

    pub fn set(&self, on: bool) {
        // Never leave a moment that allows more than both settings do.
        self.0.probe.store(false, Ordering::Release);
        self.0.on.store(on, Ordering::Release);
    }

    /// Plan, and let children try things out in a copy.
    pub fn probe(&self) {
        self.0.on.store(true, Ordering::Release);
        self.0.probe.store(true, Ordering::Release);
    }

    /// The tools of this child are bound to a copy from now on.
    pub(crate) fn in_copy(&self, child: &SessionKey) {
        let mut copied = self.0.copied.lock().unwrap_or_else(PoisonError::into_inner);
        copied.insert(child.name.clone());
    }

    fn has_copy(&self, child: &SessionKey) -> bool {
        let copied = self.0.copied.lock().unwrap_or_else(PoisonError::into_inner);
        copied.contains(&child.name)
    }

    /// Whether work with this reach runs in plan mode. It does unless the work
    /// may change things where it stands.
    #[must_use]
    pub const fn needed(reach: Reach) -> bool {
        !matches!(reach.place(envelope::Act::Write), Place::Here)
    }

    /// How far the work of this session reaches now.
    #[must_use]
    pub fn reach(&self) -> Reach {
        if !self.on() {
            Reach::Act
        } else if self.0.probe.load(Ordering::Acquire) {
            Reach::Probe
        } else {
            Reach::Look
        }
    }
}

/// Whether a delegation leaves everything as it is. An omitted mode inherits
/// the session's plan mode, which allows the child nothing but reads.
fn only_looks(call: &Call) -> bool {
    call.act.kind == Kind::Child
        && WorkerSpec::parse(&call.args).is_some_and(|spec| {
            spec.mode != Some(WorkerMode::Edit)
                && (spec.tools.iter().flatten()).all(|tool| classify(tool) == Kind::Read)
        })
}

/// Whether this starts a worker with tools that could stand in a copy.
fn works(call: &Call) -> bool {
    call.act.kind == Kind::Child
        && WorkerSpec::parse(&call.args)
            .is_some_and(|spec| spec.tools.iter().flatten().all(|tool| worker_tool(tool)))
}

struct Policy {
    parent: Option<SessionKey>,
    allow: Vec<String>,
    plan: PlanMode,
    tools: Option<BTreeSet<String>>,
    /// Work that stays in this folder needs no answer.
    workspace: Option<Workspace>,
    /// External tools that count as reads.
    read_only: ReadOnly,
}

impl Policy {
    /// Whether the launcher allowed this tool ahead of time. An external tool
    /// goes by its own name, however it is called.
    fn listed(&self, call: &Call) -> bool {
        let named = crate::external::named(&call.tool, &call.args);
        (self.allow.iter()).any(|name| name == "all" || *name == call.tool || *name == named)
    }

    /// Whether nothing the person says could allow this call now. `copied` is
    /// for a call that runs in a disposable copy.
    fn barred(&self, call: &Call, copied: bool) -> bool {
        let act = match (call.act.kind, call.tool.as_str()) {
            (Kind::Read, _) => envelope::Act::Read,
            (Kind::Outward, "shell") => envelope::Act::Command,
            (Kind::Outward, "write" | "edit") => envelope::Act::Write,
            // Another tool that is no read may do anything.
            (Kind::Outward | Kind::Child, _) => envelope::Act::Outward,
        };
        let reach = self.plan.reach();
        let runs = match reach.place(act) {
            Place::Here => true,
            Place::Copy => copied,
            Place::Nowhere => false,
        };
        let starts = call.tool == psys_runtime::CODE_TOOL
            || only_looks(call)
            || reach == Reach::Probe && works(call);
        self.tools
            .as_ref()
            .is_some_and(|tools| !tools.contains(&call.tool))
            || call.act.kind != self.read_only.kind(&call.tool, &call.args)
            || !runs && !starts
    }

    fn stays(&self, call: &Call) -> bool {
        self.workspace
            .as_ref()
            .is_some_and(|workspace| workspace.crossing(call).is_none())
    }
}

impl Rules for Policy {
    fn standing_grant(&self, key: &SessionKey, call: &Call) -> bool {
        let known = worker_tool(&call.tool) || external::is(&call.tool);
        self.parent.as_ref() == Some(key) && known && self.may_resume(key, call)
    }

    fn may_resume(&self, key: &SessionKey, call: &Call) -> bool {
        !self.plan.on()
            && self
                .tools
                .as_ref()
                .is_none_or(|tools| tools.contains(&call.tool))
            && self.parent.as_ref().is_some_and(|parent| {
                key.owner == parent.owner
                    // Every change to a sign-in needs an answer of its own.
                    && call.tool != crate::provider_auth::TOOL
                    && (key == parent || worker_tool(&call.tool))
                    && classify(&call.tool) == Kind::Outward
                    && call.act.kind == Kind::Outward
                    && (self.listed(call) || self.stays(call))
            })
    }

    /// Beside a worker's tools, a program gets external ones that only read or
    /// that the launcher allowed ahead of time. Nobody can be asked about the rest.
    fn may_program(&self, key: &SessionKey, call: &Call) -> Option<bool> {
        if !external::is(&call.tool) {
            return self.may(key, call, false);
        }
        let known = self
            .parent
            .as_ref()
            .is_none_or(|parent| key.owner == parent.owner);
        if !known || self.barred(call, self.plan.has_copy(key)) {
            return Some(false);
        }
        (call.act.kind == Kind::Read || self.listed(call)).then_some(true)
    }

    fn may(&self, key: &SessionKey, call: &Call, said_yes: bool) -> Option<bool> {
        self.judge(key, call, said_yes, self.plan.has_copy(key))
    }

    /// The parent only reads through a door that checks, and may still let its
    /// child try something out in the copy.
    fn may_lend(&self, parent: &SessionKey, child: &SessionKey, call: &Call) -> Option<bool> {
        let copied = self.plan.has_copy(child);
        match self.judge(parent, call, false, copied) {
            None if self.standing_grant(parent, call) => self.judge(parent, call, true, copied),
            other => other,
        }
    }
}

impl Policy {
    fn judge(&self, key: &SessionKey, call: &Call, said_yes: bool, copied: bool) -> Option<bool> {
        // A program can only propose calls, and each one comes here by itself.
        let program = call.tool == psys_runtime::CODE_TOOL;
        if self.barred(call, copied) {
            return Some(false);
        }
        if let Some(parent) = &self.parent
            && key != parent
        {
            if key.owner != parent.owner || !worker_tool(&call.tool) {
                return Some(false);
            }
            if self.listed(call) {
                return Some(true);
            }
        }
        let free = match &self.workspace {
            Some(_) => self.stays(call),
            None => call.act.kind == Kind::Read,
        };
        (free || program || said_yes).then_some(true)
    }
}

/// Require an answer verified by the gate for each outward action.
#[must_use]
pub fn gate() -> Gate {
    Gate::new(Box::new(Policy {
        parent: None,
        allow: Vec::new(),
        plan: PlanMode::default(),
        tools: None,
        workspace: None,
        read_only: ReadOnly::default(),
    }))
}

/// The gate of a running session. With a `workspace`, coding work and delegation
/// run at once. A call that [crosses](Workspace::crossing) needs an answer to that
/// exact call, and a child, which cannot ask, has to leave it to its parent.
/// Without one, every write, command and delegation needs an answer.
pub fn live_gate(
    parent: SessionKey,
    allow: Vec<String>,
    plan: PlanMode,
    tools: Option<BTreeSet<String>>,
    workspace: Option<Workspace>,
) -> Gate {
    external_gate(parent, allow, plan, tools, workspace, ReadOnly::default())
}

/// The same for a session with external tools, of which some only read.
pub fn external_gate(
    parent: SessionKey,
    allow: Vec<String>,
    plan: PlanMode,
    tools: Option<BTreeSet<String>>,
    workspace: Option<Workspace>,
    read_only: ReadOnly,
) -> Gate {
    Gate::new(Box::new(Policy {
        parent: Some(parent),
        allow,
        plan,
        tools,
        workspace,
        read_only,
    }))
}

pub fn worker_tool(name: &str) -> bool {
    catalog::is_read(name) || matches!(name, "write" | "edit" | "shell")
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
        relevance: None,
    })
}

/// Give the tools exactly this access.
pub fn bound(hands: Hands, access: Access) -> Hands {
    let web = web();
    let hands = hands
        .with_search(std::env::var(psys_tools::SEARCH_URL).ok())
        .with_stencil(web.search)
        .with_relevance(web.relevance);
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
    let (mut folders, mut files): (Vec<_>, Vec<_>) = private
        .iter()
        .filter(|path| path.exists())
        .cloned()
        .partition(|path| path.is_dir());
    folders.push(dir.to_owned());
    files.push(worker.to_owned());
    // An update may have replaced this program while it runs.
    files.extend(std::env::current_exe().ok().filter(|path| path.exists()));
    Ok(Kept::around(root, &files, &folders)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use psys_permission::{Answer, Decision};
    use psys_types::{Act, RunId};

    fn call(tool: &str, args: &str) -> Call {
        let act = Act {
            id: 1,
            rev: 1,
            kind: classify(tool),
        };
        Call {
            act,
            tool: tool.into(),
            args: args.into(),
        }
    }

    const FREE: [(&str, &str); 9] = [
        ("read", r#"{"path":"a"}"#),
        ("write", r#"{"path":"a","content":"b"}"#),
        (
            "edit",
            r#"{"path":"a","edits":[{"oldText":"a","newText":"b"}]}"#,
        ),
        ("shell", r#"{"command":"cargo test"}"#),
        ("read", r#"{"path":"/etc/hosts"}"#),
        ("write", r#"{"path":"../a","content":"b"}"#),
        ("shell", r#"{"command":"git push"}"#),
        ("shell", r#"{"command":"rm -rf ."}"#),
        ("delegate", r#"{"name":"a","task":"b"}"#),
    ];
    const CROSSING: [(&str, &str); 3] = [
        ("shell", r#"{"command":"rm -rf /"}"#),
        ("shell", r#"{"command":"rm -rf ~"}"#),
        ("remember", r#"{"quote":"a"}"#),
    ];

    /// Nobody is asked, and neither an answer nor an allowance from the launch
    /// opens a door that only looks.
    #[test]
    fn a_door_that_looks_runs_reads_alone_and_the_door_that_acts_adds_no_question() {
        let temp = tempfile::tempdir().unwrap();
        let parent = crate::fixture::key("parent");
        for door in psys_types::Door::ALL {
            let looks = PlanMode::needed(Reach::of(door));
            assert_eq!(looks, door.only_reads(), "{door:?}");
            let gate = |allow: &[&str]| {
                live_gate(
                    parent.clone(),
                    allow.iter().map(|name| (*name).into()).collect(),
                    PlanMode::new(looks),
                    None,
                    Some(Workspace::at(temp.path()).unwrap()),
                )
            };
            let decide = |gate: Gate, (tool, args): (&str, &str)| {
                gate.decide(&parent, RunId(1), call(tool, args), None)
            };
            for (tool, args) in [
                ("read", r#"{"path":"a"}"#),
                ("grep", r#"{"pattern":"fn main"}"#),
                ("find", r#"{"pattern":"*.rs"}"#),
                ("ls", r#"{"path":"."}"#),
            ] {
                let decision = decide(gate(&[]), (tool, args));
                assert!(matches!(decision, Decision::Allowed(_)), "{door:?} {tool}");
            }
            for work in FREE.into_iter().filter(|(tool, _)| *tool != "read") {
                let decision = decide(gate(&[]), work);
                // A child may start and meets the same gate.
                if looks && work.0 != "delegate" {
                    assert!(matches!(decision, Decision::Denied), "{door:?} {work:?}");
                    let listed = decide(gate(&["all"]), work);
                    assert!(matches!(listed, Decision::Denied), "{door:?} {work:?}");
                } else {
                    assert!(
                        matches!(decision, Decision::Allowed(_)),
                        "{door:?} {work:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_door_that_checks_lets_only_a_child_in_a_copy_change_things() {
        let temp = tempfile::tempdir().unwrap();
        let [parent, copied, other] = ["parent", "copied", "other"].map(crate::fixture::key);
        let run = RunId(1);
        let plan = PlanMode::default();
        plan.probe();
        plan.in_copy(&copied);
        let whole = Some(Workspace::at(temp.path()).unwrap());
        let gate = live_gate(parent.clone(), vec![], plan.clone(), None, whole);
        let allowed = |decision| matches!(decision, Decision::Allowed(_));
        for (tool, args) in FREE {
            let here = gate.decide(&parent, run, call(tool, args), None);
            assert_eq!(allowed(here), matches!(tool, "read" | "delegate"), "{tool}");
            let inside = gate.decide_child(&parent, &copied, run, call(tool, args));
            assert_eq!(allowed(inside), worker_tool(tool), "{tool}");
            let outside = gate.decide_child(&parent, &other, run, call(tool, args));
            assert_eq!(allowed(outside), catalog::is_read(tool), "{tool}");
        }
        for rest in ["", r#","mode":"edit""#, r#","tools":["shell"]"#] {
            let args = format!(r#"{{"name":"probe","task":"try it"{rest}}}"#);
            let started = gate.decide(&parent, run, call("delegate", &args), None);
            assert!(allowed(started), "{args}");
        }
        // Plain planning takes the copy's rights away too.
        plan.set(true);
        let (tool, args) = ("shell", r#"{"command":"cargo test"}"#);
        let now = gate.decide_child(&parent, &copied, run, call(tool, args));
        assert!(matches!(now, Decision::Denied));
    }

    #[test]
    fn a_workspace_gate_asks_once_for_exactly_the_calls_that_cross() {
        let temp = tempfile::tempdir().unwrap();
        let parent = crate::fixture::key("parent");
        let run = RunId(1);
        let gate = |plan, workspace: bool| {
            let workspace = workspace.then(|| Workspace::at(temp.path()).unwrap());
            live_gate(parent.clone(), vec![], PlanMode::new(plan), None, workspace)
        };
        let decide = |gate: &Gate, call: &Call, answer: Option<&Answer>| {
            gate.decide(&parent, run, call.clone(), answer)
        };
        let open = gate(false, true);
        for (tool, args) in FREE {
            let call = call(tool, args);
            assert!(matches!(decide(&open, &call, None), Decision::Allowed(_)));
            // Without a workspace only reads run without an answer.
            let asked = matches!(decide(&gate(false, false), &call, None), Decision::Ask);
            assert_eq!(asked, tool != "read", "{tool}");
            // Planning stays read-only. A child may start and is held to it.
            let denied = matches!(decide(&gate(true, true), &call, None), Decision::Denied);
            assert_eq!(denied, !matches!(tool, "read" | "delegate"), "{tool}");
        }
        for (tool, args) in CROSSING {
            let mut call = call(tool, args);
            assert!(matches!(decide(&open, &call, None), Decision::Ask));
            assert!(!open.may_resume(&parent, &call));
            let answer = Answer::new(&parent, run, &call);
            assert!(matches!(
                decide(&open, &call, Some(&answer)),
                Decision::Allowed(_)
            ));
            // The answer covers neither the next revision nor other arguments.
            call.act.rev += 1;
            assert!(matches!(decide(&open, &call, Some(&answer)), Decision::Ask));
            call.act.rev -= 1;
            call.args.push(' ');
            assert!(matches!(decide(&open, &call, Some(&answer)), Decision::Ask));
        }
    }

    #[test]
    fn planning_starts_children_that_only_look_and_holds_them_to_it() {
        let temp = tempfile::tempdir().unwrap();
        let (parent, child) = (crate::fixture::key("parent"), crate::fixture::key("child"));
        let run = RunId(1);
        for allow in [vec![], vec!["all".to_owned()]] {
            let workspace = Workspace::at(temp.path()).unwrap();
            let gate = live_gate(
                parent.clone(),
                allow,
                PlanMode::new(true),
                None,
                Some(workspace),
            );
            for (rest, starts) in [
                ("", true),
                (r#","mode":"read_only""#, true),
                (r#","tools":["read","grep"]"#, true),
                (r#","mode":"edit""#, false),
                (r#","tools":["read","shell"]"#, false),
                (r#","mode":"read_only","surprise":1"#, false),
            ] {
                let args = format!(r#"{{"name":"scout","task":"look"{rest}}}"#);
                let judged = gate.decide(&parent, run, call("delegate", &args), None);
                assert_eq!(matches!(judged, Decision::Allowed(_)), starts, "{args}");
                // A child still cannot delegate.
                let nested = gate.decide_child(&parent, &child, run, call("delegate", &args));
                assert!(matches!(nested, Decision::Denied), "{args}");
            }
            for (tool, args) in &FREE[..8] {
                let judged = gate.decide_child(&parent, &child, run, call(tool, args));
                assert_eq!(
                    matches!(judged, Decision::Allowed(_)),
                    *tool == "read",
                    "{tool}"
                );
            }
            for tool in ["ls", "grep", "find"] {
                let judged = gate.decide_child(&parent, &child, run, call(tool, "{}"));
                assert!(matches!(judged, Decision::Allowed(_)), "{tool}");
            }
        }
    }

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
    fn a_child_codes_as_freely_as_its_parent_and_cannot_wipe() {
        let temp = tempfile::tempdir().unwrap();
        let (parent, child) = (crate::fixture::key("parent"), crate::fixture::key("child"));
        let workspace = Workspace::at(temp.path()).unwrap();
        let gate = live_gate(
            parent.clone(),
            vec![],
            PlanMode::default(),
            None,
            Some(workspace),
        );
        let decide = |call| gate.decide_child(&parent, &child, RunId(1), call);
        for (tool, args) in &FREE[..8] {
            assert!(matches!(decide(call(tool, args)), Decision::Allowed(_)));
        }
        // Children never delegate.
        assert!(matches!(
            decide(call(FREE[8].0, FREE[8].1)),
            Decision::Denied
        ));
        for (tool, args) in CROSSING {
            assert!(!matches!(decide(call(tool, args)), Decision::Allowed(_)));
        }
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

    #[test]
    fn only_a_first_exact_edit_that_leaves_an_anchor_is_reversible() {
        let judge = |tool: &str, args: &str, reason| {
            let act = Act {
                id: 1,
                rev: 1,
                kind: Kind::Outward,
            };
            let call = Call {
                act,
                tool: tool.into(),
                args: args.into(),
            };
            reversible(&call, reason)
        };
        let edit = r#"{"path":"f","edits":[{"oldText":"a","newText":"b"}]}"#;
        assert!(judge("edit", edit, Reason::Permission));
        let two =
            r#"{"path":"f","edits":[{"oldText":"a","newText":"b"},{"oldText":"c","newText":"d"}]}"#;
        assert!(judge("edit", two, Reason::Permission));
        for reason in [Reason::Unknown, Reason::RetryPermission] {
            assert!(!judge("edit", edit, reason));
        }
        for (tool, args) in [
            (
                "edit",
                r#"{"path":"f","edits":[{"oldText":"a","newText":"b"},{"oldText":"c","newText":""}]}"#,
            ),
            (
                "edit",
                r#"{"path":"f","edits":[{"oldText":"a","newText":"b"}],"reversible":true}"#,
            ),
            (
                "edit",
                r#"{"path":"f","edits":[{"oldText":"a","newText":"new"},{"oldText":"c","newText":"new"}]}"#,
            ),
            (
                "edit",
                r#"{"path":"f","edits":[{"oldText":"a","newText":"new"},{"oldText":"c","newText":"newer"}]}"#,
            ),
            ("edit", "not json"),
            ("write", r#"{"path":"f","content":"b"}"#),
            ("shell", r#"{"command":"true"}"#),
            ("read", r#"{"path":"f"}"#),
            ("delegate", r#"{"name":"n","task":"t"}"#),
            ("future_tool", edit),
        ] {
            assert!(!judge(tool, args, Reason::Permission), "{tool} {args}");
        }
    }
}
