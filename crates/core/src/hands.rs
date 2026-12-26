// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Bind the CLI's session tools to the installed worker and permission policy.
use crate::{cli::Exit, program::Failure};
use psyche_permission::{Gate, Rules};
use psyche_record::tools::Tools;
use psyche_tools::{Hands, catalog};
use psyche_types::{Call, Kind, SessionKey};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;

pub use psyche_tools::tools;

/// Use the same read set as the worker when recording model proposals.
#[must_use]
pub fn classify(name: &str) -> Kind {
    if catalog::is_read(name) {
        Kind::Read
    } else {
        Kind::Outward
    }
}

struct Policy;

impl Rules for Policy {
    fn may(&self, _: &SessionKey, call: &Call, said_yes: bool) -> Option<bool> {
        match (call.act.kind, catalog::is_read(&call.tool)) {
            (Kind::Read, true) => Some(true),
            (Kind::Outward, false) => said_yes.then_some(true),
            (Kind::Read, false) | (Kind::Outward, true) | (Kind::Child, _) => Some(false),
        }
    }
}

/// Require an answer verified by the gate for each outward action.
#[must_use]
pub fn gate() -> Gate {
    Gate::new(Box::new(Policy))
}

/// Bind the authenticated session to the worker installed beside `psyche`.
///
/// # Errors
///
/// Fails if the worker is unavailable or the tools could access their own
/// executable or journal through the working folder.
pub fn hands(key: SessionKey, folder: &str, dir: &Path) -> Result<Arc<dyn Tools>, Failure> {
    let root = Path::new(folder).canonicalize()?;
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
    if worker.starts_with(&root) || dir.canonicalize()?.starts_with(&root) {
        return Err(Failure::new(
            Exit::Config,
            "keep psyche-worker and the sessions directory outside the working folder",
        ));
    }
    Ok(Arc::new(Hands::new(key, root, worker)))
}
