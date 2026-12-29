// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Bind the CLI's session tools to the worker installed beside `psyche`.
use crate::{cli::Exit, program::Failure};
use psys_kit::hands::Unbound;
pub(crate) use psys_kit::hands::{
    access, classify, gate, live_gate, reversible, tools, worker_tool,
};
use psys_record::tools::Tools;
use psys_runtime::ChildHands;
use psys_tools::Access;
use psys_types::{ChildGrant, SessionKey};
use std::{
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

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

/// # Errors
///
/// Fails if the worker is unavailable or the tools could access their own
/// executable or journal through the working folder.
pub(crate) fn hands(
    key: SessionKey,
    folder: &str,
    dir: &Path,
    access: Access,
) -> Result<Arc<dyn Tools>, Failure> {
    psys_kit::hands::hands(key, folder, dir, &worker()?, access).map_err(unbound)
}

pub(crate) fn children(
    parent: &ChildGrant,
    dir: &Path,
    access: Access,
) -> Result<Arc<ChildHands>, Failure> {
    Ok(psys_kit::children::factory(
        parent,
        dir,
        &worker()?,
        access,
    )?)
}
