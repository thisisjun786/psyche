// SPDX-License-Identifier: AGPL-3.0-only
//! Let the model call its tools from a short program, whatever provider it
//! comes from. Off unless a host turns it on. Turn it on when work joins many
//! results that no one command reaches, as with external MCP, web or per-record
//! tools. Leave it off when a shell or `grep` answers in one call, since every
//! request pays for one more tool definition.
use crate::hands::Unbound;
use psys_runtime::{CODE_TOOL, Parts, code_tool};
pub use psys_tools::code_mode::{CodeMode, worker_entry};
use psys_types::Opening;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;

/// The person's own switch, `on` or `off`. It wins over a product's choice.
pub const SWITCH: &str = "PSYCHE_CODE_MODE";

/// Whether to [`offer`] the tool to a new session. `product` is what the
/// product chose, such as `Feature::CodeMode` in its contract.
///
/// # Errors
///
/// Fails if [`SWITCH`] has another value.
pub fn wanted(product: bool) -> Result<bool, String> {
    choice(std::env::var_os(SWITCH).as_deref(), product)
}

fn choice(switch: Option<&std::ffi::OsStr>, product: bool) -> Result<bool, String> {
    match switch.map(std::ffi::OsStr::to_str) {
        None => Ok(product),
        Some(Some("on")) => Ok(true),
        Some(Some("off")) => Ok(false),
        Some(_) => Err(format!("{SWITCH} must be on or off")),
    }
}

/// Add the tool to a new session's opening. A program gets only the tools the
/// session already has, so call this after every other one is in place, and
/// never for a saved session. `usable` says which tools a program may have, such as
/// [`program_tool`].
/// Without any such tool nothing is added.
pub fn offer(opening: &mut Opening, usable: fn(&str) -> bool) {
    if offered(opening) || !opening.tools.iter().any(|tool| usable(&tool.name)) {
        return;
    }
    opening.grant.tools.push(CODE_TOOL.into());
    let external = opening
        .tools
        .iter()
        .any(|tool| tool.name == crate::external::FIND);
    opening
        .tools
        .push(code_tool(external && usable(crate::external::FIND)));
}

/// Whether a program may have this tool: what a delegated worker may, and external
/// tools. The gate judges each call.
#[must_use]
pub fn program_tool(name: &str) -> bool {
    crate::hands::worker_tool(name) || crate::external::is(name)
}

/// Whether this opening, new or saved, has the tool.
#[must_use]
pub fn offered(opening: &Opening) -> bool {
    opening.tools.iter().any(|tool| tool.name == CODE_TOOL)
}

/// Run the programs of a session in `worker`, a program that calls
/// [`worker_entry`] first, such as `psyche-worker`. The tools of the programs
/// come from `Parts::child_hands` and `Parts::child_tools`.
///
/// # Errors
///
/// Fails if `worker` cannot be run.
pub fn enable(parts: &mut Parts, worker: &Path) -> Result<(), Unbound> {
    let worker = worker.canonicalize().map_err(|_| Unbound::Missing)?;
    let metadata = worker.metadata()?;
    if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
        return Err(Unbound::NotExecutable);
    }
    parts.scripts = Some(Arc::new(CodeMode::new(worker)));
    Ok(())
}

#[test]
fn the_persons_switch_wins_over_the_product() {
    for product in [true, false] {
        assert_eq!(choice(None, product), Ok(product));
        assert_eq!(choice(Some("on".as_ref()), product), Ok(true));
        assert_eq!(choice(Some("off".as_ref()), product), Ok(false));
        assert!(choice(Some("yes".as_ref()), product).is_err());
    }
}
