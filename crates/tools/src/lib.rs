//! Session tools. Parsing arguments does not authorize execution.
pub mod catalog;
mod hands;
pub mod location;
pub mod output;
mod process;
mod tree;
pub use catalog::Access;
pub use hands::Hands;
#[doc(hidden)]
pub use tree::Background;

/// Where the host names its own search service for the web tools' worker.
pub const SEARCH_URL: &str = "PSYCHE_WEB_SEARCH_URL";

/// Worker exit status reserved for a known tool failure.
pub const TOOL_FAILED: u8 = 2;

/// Worker stderr notification. The launch remains live until cleanup finishes.
pub const CLEANUP_UNCONFIRMED: &str = "\n[psyche: cleanup unconfirmed]\n";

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
pub fn tools() -> Vec<psyche_types::Tool> {
    tools_for(Access::Session)
}

/// The same tools and arguments, described for the access they will have.
pub fn tools_for(access: Access) -> Vec<psyche_types::Tool> {
    catalog::catalog_for(access)
        .into_iter()
        .map(|entry| psyche_types::Tool {
            name: entry["name"].as_str().unwrap().into(),
            about: entry["about"].as_str().unwrap().into(),
            schema: psyche_types::Json(entry["schema"].to_string()),
        })
        .collect()
}
