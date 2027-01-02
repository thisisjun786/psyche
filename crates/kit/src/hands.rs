// SPDX-License-Identifier: AGPL-3.0-only
//! Judge a session's calls by its permission policy. With the feature `tools`, also
//! bind its tools to the installed worker.
#[cfg(feature = "tools")]
mod bind;

use crate::boundary::Workspace;
use crate::external::{self, ReadOnly};
#[cfg(feature = "tools")]
pub(crate) use bind::{Coding, kept};
#[cfg(feature = "tools")]
pub use bind::{
    Unbound, WebAccess, access, bound, checked_worker, hands, slot_hands, tools, use_web,
    workspace_hands, workspace_tools,
};
use psys_outlets::catalog;
use psys_outlets::envelope::{self, Place, Reach};
use psys_permission::{Gate, Rules};
use psys_runtime::{Reason, WorkerMode, WorkerSpec};
use psys_types::{Call, Kind, SessionKey};
use std::collections::BTreeSet;
use std::sync::{
    Arc, Mutex, PoisonError,
    atomic::{AtomicBool, Ordering},
};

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
                | crate::tool_help::HELP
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

/// The kind of one call. [`provider_auth`](crate::provider_auth), [`forge`](crate::forge),
/// [`browser`](crate::browser), [`desktop`](crate::desktop), [`scenario`](crate::scenario) and
/// [`space`](crate::space) read and act, so their arguments decide. By name alone they act.
#[must_use]
pub fn classify_call(name: &str, args: &str) -> Kind {
    match name {
        crate::provider_auth::TOOL => crate::provider_auth::kind(args),
        crate::forge::TOOL => crate::forge::kind(args),
        crate::browser::TOOL => crate::browser::kind(args),
        crate::desktop::TOOL => crate::desktop::kind(args),
        crate::scenario::TOOL => crate::scenario::kind(args),
        crate::space::TOOL => crate::space::kind(args),
        _ => classify(name),
    }
}

/// Whether this call agrees to a delivery in the person's name. Only their own answer to exactly
/// this call allows it, whatever the launcher or the session allows.
#[must_use]
pub fn agreement(name: &str, args: &str) -> bool {
    name == crate::scenario::TOOL && crate::scenario::agrees(args)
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
    #[cfg(feature = "tools")]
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
            .is_some_and(|spec| spec.tools.iter().flatten().all(|tool| child_tool(tool)))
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
                    // An answer to a change of a sign-in or to an agreement serves that call only.
                    && call.tool != crate::provider_auth::TOOL
                    && !agreement(&call.tool, &call.args)
                    && (key == parent || worker_tool(&call.tool))
                    && classify(&call.tool) == Kind::Outward
                    && call.act.kind == Kind::Outward
                    && (self.listed(call) || self.stays(call))
            })
    }

    /// Beside a worker's tools, a program gets the external ones that need no
    /// question. Nobody can be asked about the rest.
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
        (call.act.kind == Kind::Read || self.listed(call) || self.stays(call)).then_some(true)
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
            if key.owner != parent.owner || !child_tool(&call.tool) {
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

/// The gate of a running session. With a `workspace`, all work runs at once, also
/// that of external tools. A call that [crosses](Workspace::crossing) needs an answer to that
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

/// A tool that the worker program runs.
pub fn worker_tool(name: &str) -> bool {
    catalog::is_read(name) || matches!(name, "write" | "edit" | "shell")
}

/// What a delegated child may have: the worker's tools, and the one that reads
/// back its own journal. Hand it to `Parts::child_tools` and serve the latter with
/// [`look_back::children`](crate::look_back::children). With it the child's long
/// results fold as the parent's do.
#[must_use]
pub fn child_tool(name: &str) -> bool {
    worker_tool(name) || name == crate::look_back::LOOK_BACK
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

    const FREE: [(&str, &str); 11] = [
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
        ("remember", r#"{"quote":"a"}"#),
        (external::CALL, r#"{"name":"pier__paint","arguments":{}}"#),
    ];
    const CROSSING: [(&str, &str); 2] = [
        ("shell", r#"{"command":"rm -rf /"}"#),
        ("shell", r#"{"command":"rm -rf ~"}"#),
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

    #[cfg(feature = "tools")]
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
