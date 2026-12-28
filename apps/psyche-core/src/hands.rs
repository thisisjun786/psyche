// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Bind the CLI's session tools to the installed worker and permission policy.
use crate::{cli::Exit, program::Failure};
use psyche_permission::{Gate, Rules};
use psyche_record::tools::Tools;
use psyche_runtime::Reason;
use psyche_tools::{Access, Hands, catalog};
use psyche_types::{Call, Kind, SessionKey};
use std::collections::BTreeSet;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;

/// The invocation's access. A saved session records only its opening tools.
pub(crate) fn access(full: bool) -> Access {
    if full { Access::Full } else { Access::Confined }
}

pub(crate) fn tools(access: Access) -> Vec<psyche_types::Tool> {
    let mut tools = psyche_tools::tools_for(access);
    tools.push(psyche_runtime::delegate_tool());
    tools
}

/// Use the same read set as the worker when recording model proposals.
#[must_use]
pub fn classify(name: &str) -> Kind {
    if name == "delegate" {
        Kind::Child
    } else if catalog::is_read(name) {
        Kind::Read
    } else {
        Kind::Outward
    }
}

/// Whether swapping each pair of this `edit` gives an inverse the worker could
/// accept, judged without reading the file. Any other tool counts as
/// irreversible, and so does a retry that may have already run.
#[must_use]
pub(crate) fn reversible(call: &Call, reason: Reason) -> bool {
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

struct Policy {
    parent: Option<SessionKey>,
    allow: Vec<String>,
    plan: bool,
    tools: Option<BTreeSet<String>>,
}

impl Rules for Policy {
    fn standing_grant(&self, key: &SessionKey, call: &Call) -> bool {
        self.parent.as_ref() == Some(key) && worker_tool(&call.tool) && self.may_resume(key, call)
    }

    fn may_resume(&self, key: &SessionKey, call: &Call) -> bool {
        !self.plan
            && self
                .tools
                .as_ref()
                .is_none_or(|tools| tools.contains(&call.tool))
            && self.parent.as_ref().is_some_and(|parent| {
                key.owner == parent.owner
                    && (key == parent || worker_tool(&call.tool))
                    && classify(&call.tool) == Kind::Outward
                    && call.act.kind == Kind::Outward
                    && self.allow.iter().any(|s| s == "all" || s == &call.tool)
            })
    }

    fn may(&self, key: &SessionKey, call: &Call, said_yes: bool) -> Option<bool> {
        if self
            .tools
            .as_ref()
            .is_some_and(|tools| !tools.contains(&call.tool))
            || call.act.kind != classify(&call.tool)
            || (self.plan && call.act.kind != Kind::Read)
        {
            return Some(false);
        }
        if let Some(parent) = &self.parent
            && key != parent
        {
            if key.owner != parent.owner || !worker_tool(&call.tool) {
                return Some(false);
            }
            if self.allow.iter().any(|s| s == "all" || s == &call.tool) {
                return Some(true);
            }
        }
        match call.act.kind {
            Kind::Read => Some(true),
            Kind::Outward | Kind::Child => said_yes.then_some(true),
        }
    }
}

/// Require an answer verified by the gate for each outward action.
#[must_use]
pub fn gate() -> Gate {
    Gate::new(Box::new(Policy {
        parent: None,
        allow: Vec::new(),
        plan: false,
        tools: None,
    }))
}

pub(crate) fn live_gate(
    parent: SessionKey,
    allow: Vec<String>,
    plan: bool,
    tools: Option<BTreeSet<String>>,
) -> Gate {
    Gate::new(Box::new(Policy {
        parent: Some(parent),
        allow,
        plan,
        tools,
    }))
}

pub(crate) fn worker_tool(name: &str) -> bool {
    catalog::is_read(name) || matches!(name, "write" | "edit" | "shell")
}

/// Bind the authenticated session to the worker installed beside `psyche`.
///
/// # Errors
///
/// Fails if the worker is unavailable or the tools could access their own
/// executable or journal through the working folder.
pub fn hands(
    key: SessionKey,
    folder: &str,
    dir: &Path,
    access: Access,
) -> Result<Arc<dyn Tools>, Failure> {
    let root = Path::new(folder).canonicalize()?;
    let worker = checked_worker(&root, dir)?;
    Ok(Arc::new(bound(Hands::new(key, root, worker), access)))
}

/// Confine unless this invocation was explicitly given full access.
pub(crate) fn bound(hands: Hands, access: Access) -> Hands {
    if access == Access::Full {
        hands.with_full_access()
    } else {
        hands.with_confinement(true)
    }
}

pub(crate) fn checked_worker(root: &Path, dir: &Path) -> Result<std::path::PathBuf, Failure> {
    let sibling = std::env::current_exe()?.with_file_name("psyche-worker");
    let worker = sibling.canonicalize().map_err(|_| {
        Failure::new(
            Exit::Config,
            "install psyche-worker beside psyche with cargo install --path crates/tools",
        )
    })?;
    let metadata = worker.metadata()?;
    if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
        return Err(Failure::new(
            Exit::Config,
            "psyche-worker must be executable",
        ));
    }
    if worker.starts_with(root) || dir.canonicalize()?.starts_with(root) {
        return Err(Failure::new(
            Exit::Config,
            "keep psyche-worker and the sessions directory outside the working folder",
        ));
    }
    Ok(worker)
}

#[cfg(test)]
mod tests {
    use super::*;
    use psyche_types::Act;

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
