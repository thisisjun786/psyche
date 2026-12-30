// SPDX-License-Identifier: AGPL-3.0-only
//! The default text policy, which changes nothing ([decision 0010]).
//!
//! These names mark where a rule would apply if the owner brings one back.
//!
//! [decision 0010]: https://github.com/thisisjun786/psyche/blob/main/docs/decisions/0010-protect-the-act-not-the-tool.md

/// Stands for a hidden value in text masked by an earlier version.
pub const SECRET: &str = "«redacted-secret»";
/// Stands for each line of a private key masked by an earlier version.
pub const KEY_MASK: &str = "[REDACTED PRIVATE KEY]";

/// Length of the marker that `text` starts with, or zero.
pub fn marker_len(text: &str) -> usize {
    [SECRET, KEY_MASK]
        .into_iter()
        .find(|marker| text.starts_with(marker))
        .map_or(0, str::len)
}

/// Return `text` unchanged.
pub fn model_content(text: &str) -> String {
    text.to_owned()
}

/// Return `text` unchanged, whatever file it came from.
pub fn file_content(text: &str, _secret_file: bool) -> String {
    text.to_owned()
}

/// A line is complete at its newline.
pub fn continues_line(_text: &str) -> bool {
    false
}

/// All text is decided as soon as it arrives.
pub fn undecided_start(text: &str) -> usize {
    text.len()
}

/// No later text needs what came before it.
pub fn discardable_prefix(text: &str) -> usize {
    text.len()
}
