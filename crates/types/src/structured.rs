// SPDX-License-Identifier: AGPL-3.0-only
//! How a tool result holds structured data beside its text. Both stay one text
//! in the journal, so masking, withdrawal and the model's view cover them alike.
//! A program that calls tools gets the parts back.
//!
//! Read the parts only from a tool that [`declares`] them. In the output of any
//! other one, such as a command, the same words are ordinary text.
use alloc::{format, string::String};

/// Looks up external tools.
pub const FIND_TOOL: &str = "find_tools";
/// Between a server and its tool in the name of an external tool. No built-in
/// tool has it.
pub const BETWEEN: &str = "__";

const DATA: &str = "Structured result";
const DETAILS: &str = "Error details: ";

/// Whether results of this tool are written by [`with_data`] and [`with_details`].
#[must_use]
pub fn declares(tool: &str) -> bool {
    tool == crate::CALL_TOOL || tool == FIND_TOOL || tool.contains(BETWEEN)
}

/// The parts of one result.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Parts<'a> {
    pub text: &'a str,
    /// One JSON value.
    pub data: Option<&'a str>,
    /// What to know about the data, such as why it does not have the declared shape.
    pub warning: Option<&'a str>,
    /// One JSON object that says why the call failed.
    pub details: Option<&'a str>,
}

/// Add one JSON value that has no line breaks. `warning` is a single line.
#[must_use]
pub fn with_data(text: &str, data: &str, warning: Option<&str>) -> String {
    let space = if text.is_empty() { "" } else { "\n" };
    match warning {
        Some(warning) => format!("{text}{space}{DATA} ({warning}):\n{data}"),
        None => format!("{text}{space}{DATA}:\n{data}"),
    }
}

/// Add why the call failed, as one JSON object without line breaks.
#[must_use]
pub fn with_details(text: &str, details: &str) -> String {
    let space = if text.is_empty() { "" } else { "\n" };
    format!("{text}{space}{DETAILS}{details}")
}

/// The parts that [`with_data`] and [`with_details`] joined.
#[must_use]
pub fn parts(whole: &str) -> Parts<'_> {
    let mut parts = Parts {
        text: whole,
        ..Parts::default()
    };
    let (before, last) = last_line(parts.text);
    if let Some(details) = last.strip_prefix(DETAILS) {
        parts.details = Some(details);
        parts.text = before;
    }
    let (before, data) = last_line(parts.text);
    let (text, title) = last_line(before);
    let title = title.strip_prefix(DATA).and_then(|t| t.strip_suffix(':'));
    if let Some(title) = title {
        let warning = title.strip_prefix(" (").and_then(|t| t.strip_suffix(')'));
        if title.is_empty() || warning.is_some() {
            parts.data = Some(data);
            parts.warning = warning;
            parts.text = text;
        }
    }
    parts
}

fn last_line(text: &str) -> (&str, &str) {
    text.rsplit_once('\n').unwrap_or(("", text))
}

#[test]
fn joined_parts_come_back_and_other_text_stays_whole() {
    for text in ["", "one", "one\ntwo"] {
        for warning in [None, Some("missing id (at /items/0)")] {
            let joined = with_data(text, r#"{"a":1}"#, warning);
            let mut expected = Parts {
                text,
                data: Some(r#"{"a":1}"#),
                warning,
                details: None,
            };
            assert_eq!(parts(&joined), expected);
            let failed = with_details(&joined, "{}");
            expected.details = Some("{}");
            assert_eq!(parts(&failed), expected);
        }
        let failed = with_details(text, "{}");
        assert_eq!((parts(&failed).text, parts(&failed).data), (text, None));
    }
    for text in [
        "",
        "{}",
        "a\n{}",
        "Structured results:\n{}",
        "Structured result: 1",
    ] {
        assert_eq!(
            parts(text),
            Parts {
                text,
                ..Parts::default()
            }
        );
    }
}
