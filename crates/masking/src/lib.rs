// SPDX-License-Identifier: AGPL-3.0-only
//! Masking rules that a host calls by name. Nothing here runs automatically.
//!
//! The functions at the root of the crate are the default policy: they return
//! text and JSON unchanged ([decision 0010]). The detectors are in [`rules`]
//! under the same names, so calling one is always a visible choice.
//!
//! [decision 0010]: https://github.com/thisisjun786/psyche/blob/main/docs/decisions/0010-protect-the-act-not-the-tool.md

use serde_json::Value;

pub mod rules;

// These act only on values, lines or markers that the caller supplies.
pub use rules::{
    Exact, Held, KEY_MARKER, KEY_MASK, KeyBlocks, KeyLine, SECRET, exact, interrupted, luhn,
    marker_len, strip_dropped_controls,
};

macro_rules! unchanged {
    ($($name:ident)*) => {$(
        #[doc = concat!("Return `text` unchanged. See [`rules::", stringify!($name), "`] for the detector.")]
        pub fn $name(text: &str) -> String {
            text.to_owned()
        }
    )*};
}
unchanged!(model_content stored captured url_credentials key_blocks cut_key_blocks);

/// Return `text` unchanged. See [`rules::file_content`] for the detector.
pub fn file_content(text: &str, _secret_file: bool) -> String {
    text.to_owned()
}

/// Hide only the values in `hidden`. See [`rules::card`] for the detector.
pub fn card(text: &str, hidden: &[String]) -> String {
    exact(hidden, text)
}

/// The default policy changes no text. See [`rules::would_mask`] for the detector.
pub fn would_mask(_text: &str) -> bool {
    false
}

/// Return `content` unchanged. See [`rules::stored_json`] for the detector.
pub fn stored_json(content: &Value) -> Value {
    content.clone()
}

/// Return `content` unchanged. See [`rules::captured_json`] for the detector.
pub fn captured_json(content: &Value) -> Value {
    content.clone()
}

/// A line is complete at its newline. See [`rules::continues_line`] for the detector.
pub fn continues_line(_text: &str) -> bool {
    false
}

/// All text is decided. See [`rules::undecided_start`] for the detector.
pub fn undecided_start(text: &str) -> usize {
    text.len()
}

/// No later match needs earlier text. See [`rules::discardable_prefix`] for the detector.
pub fn discardable_prefix(text: &str) -> usize {
    text.len()
}
