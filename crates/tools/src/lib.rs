//! Session tools. Parsing arguments does not authorize execution.
pub mod catalog;
pub mod code_mode;
#[doc(hidden)]
pub mod excerpt;
mod hands;
mod idle;
mod kept;
pub mod mcp;
pub mod outbound;
pub mod output;
#[doc(hidden)]
pub mod pipeline;
mod process;
pub mod repeat;
#[doc(hidden)]
pub mod searches;
#[doc(hidden)]
pub mod shell;
pub mod spotlight;
#[doc(hidden)]
pub mod stencil;
mod tree;
pub use catalog::Access;
pub use hands::Hands;
pub use kept::Kept;
#[doc(hidden)]
pub use kept::location as open_location;
/// Which files are no text. The worker builds on this crate alone.
pub use psys_outlets::media;
pub use stencil::StencilSearch;
#[doc(hidden)]
pub use tree::Background;
#[cfg(target_os = "macos")]
#[doc(hidden)]
pub use tree::{SlotProcess, slot_processes};

/// Where the host names its own search service for the worker of `web_search`.
pub const SEARCH_URL: &str = "PSYCHE_WEB_SEARCH_URL";

/// Worker exit status reserved for a known tool failure.
pub const TOOL_FAILED: u8 = 2;

/// Worker stderr notification. The launch remains live until cleanup finishes.
pub const CLEANUP_UNCONFIRMED: &str = "\n[psyche: cleanup unconfirmed]\n";

/// Whether this process ignores a closed terminal, as under `nohup`. Ask before
/// installing a handler, because a handler replaces that choice.
pub fn ignores_hangup() -> bool {
    // SAFETY: sigaction is plain data, for which zero is valid. A null new
    // action only reads the current one.
    unsafe {
        let mut current: libc::sigaction = std::mem::zeroed();
        libc::sigaction(libc::SIGHUP, std::ptr::null(), &raw mut current) == 0
            && current.sa_sigaction == libc::SIG_IGN
    }
}

/// End background jobs of the calling worker only. With `keep`, leave the
/// detached ones running.
#[doc(hidden)]
pub fn finish_background(
    keep: bool,
    #[cfg(target_os = "macos")] reader: std::io::PipeReader,
) -> std::io::Result<tree::Background> {
    let pid = std::process::id();
    let marker = std::env::var("PSYCHE_LAUNCH").map_err(|_| std::io::ErrorKind::InvalidInput)?;
    tree::cleanup(
        pid,
        &marker,
        keep,
        #[cfg(target_os = "macos")]
        reader,
    )
}

/// Freeze this catalog when opening the session. On resume use its record.
pub fn tools() -> Vec<psys_types::Tool> {
    tools_for(Access::Session)
}

/// The same tools and arguments, described for the access they will have.
pub fn tools_for(access: Access) -> Vec<psys_types::Tool> {
    catalog::catalog_for(access)
        .into_iter()
        .map(|entry| psys_types::Tool {
            name: entry["name"].as_str().unwrap().into(),
            about: entry["about"].as_str().unwrap().into(),
            schema: psys_types::Json(entry["schema"].to_string()),
        })
        .collect()
}
