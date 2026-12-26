// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Bind the CLI's session tools to the installed worker and permission policy.
use crate::{cli::Exit, program::Failure};
use psyche_permission::{Gate, Rules};
use psyche_record::tools::Tools;
use psyche_tools::{Hands, catalog};
use psyche_types::{Call, Kind, RunId, SessionKey};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;

pub(crate) fn tools() -> Vec<psyche_types::Tool> {
    let mut tools = psyche_tools::tools();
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

struct Policy {
    parent: Option<SessionKey>,
    allow: Vec<String>,
    started_run: Option<RunId>,
}

impl Rules for Policy {
    fn may_resume(&self, key: &SessionKey, call: &Call) -> bool {
        self.parent.as_ref().is_some_and(|parent| {
            key.owner == parent.owner
                && (key == parent || worker_tool(&call.tool))
                && classify(&call.tool) == Kind::Outward
                && call.act.kind == Kind::Outward
                && self.allow.iter().any(|s| s == "all" || s == &call.tool)
        })
    }

    fn may(&self, key: &SessionKey, call: &Call, said_yes: bool) -> Option<bool> {
        if call.act.kind != classify(&call.tool) {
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

    fn may_in(&self, key: &SessionKey, run: RunId, call: &Call, said_yes: bool) -> Option<bool> {
        if call.act.kind != classify(&call.tool) {
            return Some(false);
        }
        if let Some(parent) = &self.parent
            && key == parent
            && call.act.kind == Kind::Outward
            && self.started_run == Some(run)
            && self.allow.iter().any(|s| s == "all" || s == &call.tool)
        {
            return Some(true);
        }
        self.may(key, call, said_yes)
    }
}

/// Require an answer verified by the gate for each outward action.
#[must_use]
pub fn gate() -> Gate {
    Gate::new(Box::new(Policy {
        parent: None,
        allow: Vec::new(),
        started_run: None,
    }))
}

pub(crate) fn live_gate(
    parent: SessionKey,
    allow: Vec<String>,
    started_run: Option<RunId>,
) -> Gate {
    Gate::new(Box::new(Policy {
        parent: Some(parent),
        allow,
        started_run,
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
pub fn hands(key: SessionKey, folder: &str, dir: &Path) -> Result<Arc<dyn Tools>, Failure> {
    let root = Path::new(folder).canonicalize()?;
    let worker = checked_worker(&root, dir)?;
    Ok(Arc::new(Hands::new(key, root, worker)))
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
