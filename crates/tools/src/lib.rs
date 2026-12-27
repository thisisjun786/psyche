//! Session tools. Parsing arguments does not authorize execution.
pub mod catalog;
mod hands;
pub mod location;
pub mod output;
mod process;
mod tree;
pub use hands::Hands;

/// Worker exit status reserved for a known tool failure.
pub const TOOL_FAILED: u8 = 2;

/// Worker stderr notification. The launch remains live until cleanup finishes.
pub const CLEANUP_UNCONFIRMED: &str = "\n[psyche: cleanup unconfirmed]\n";

/// End background jobs of the calling worker only.
#[doc(hidden)]
pub fn finish_background(
    #[cfg(target_os = "macos")] reader: std::io::PipeReader,
) -> std::io::Result<bool> {
    let pid = std::process::id();
    let marker = std::env::var("PSYCHE_LAUNCH").map_err(|_| std::io::ErrorKind::InvalidInput)?;
    tree::cleanup(
        pid,
        &marker,
        #[cfg(target_os = "macos")]
        reader,
    )
}

/// Freeze this catalog when opening the session. On resume use its record.
pub fn tools() -> Vec<psyche_types::Tool> {
    catalog::catalog()
        .into_iter()
        .map(|entry| psyche_types::Tool {
            name: entry["name"].as_str().unwrap().into(),
            about: entry["about"].as_str().unwrap().into(),
            schema: psyche_types::Json(entry["schema"].to_string()),
        })
        .collect()
}
