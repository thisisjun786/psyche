// SPDX-License-Identifier: AGPL-3.0-only
//! Bounds on the part of a tool result that a model sees. The journal keeps
//! the whole masked text, so a boundary here never loses or splits a secret.
use crate::How;
use alloc::{borrow::Cow, format, string::String};
use core::ops::Range;

/// The most bytes of one result that a request carries.
pub const VIEW: usize = 48 * 1024;

/// Choose the default view of a masked result. The end of shell output holds
/// its diagnostics, and an interrupted result ends with its status. Anything
/// else is read from the start.
pub fn view(tool: Option<&str>, how: How, text: &str) -> Range<usize> {
    if text.len() <= VIEW {
        return 0..text.len();
    }
    if tool == Some("shell") || matches!(how, How::Cut | How::Unknown) {
        text.ceil_char_boundary(text.len() - VIEW)..text.len()
    } else {
        0..text.floor_char_boundary(VIEW)
    }
}

/// Text for the model. `recorded` is the view saved with the result and
/// `range` the one in effect, which a later shortening can narrow further.
///
/// Only a large result recorded in part names its omitted bytes. A result
/// recorded whole keeps the exact text of requests sent by earlier versions,
/// and a caller's own view of a small one is sent as chosen.
pub fn shown<'a>(
    text: &'a str,
    recorded: &Range<usize>,
    range: &Range<usize>,
) -> Option<Cow<'a, str>> {
    let part = text.get(range.clone())?;
    let whole = recorded.start == 0 && recorded.end >= text.len();
    if whole || text.len() <= VIEW {
        return Some(Cow::Borrowed(part));
    }
    let mut out = String::new();
    if range.start > 0 {
        out = format!("[{} earlier bytes of output omitted.]\n", range.start);
    }
    out.push_str(part);
    let rest = text.len() - range.end;
    if rest > 0 {
        out.push_str(&format!(
            "\n[{rest} more bytes of output omitted. Request a smaller part to see them.]"
        ));
    }
    Some(Cow::Owned(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_large_result_keeps_the_useful_end_within_the_limit() {
        let text = format!("first{}last", "🍊".repeat(VIEW));
        for (tool, how, tail) in [
            (Some("shell"), How::Done, true),
            (Some("read"), How::Failed, false),
            (Some("read"), How::Cut, true),
            (None, How::Unknown, true),
            (None, How::Done, false),
        ] {
            let range = view(tool, how, &text);
            let part = &text[range.clone()];
            assert!(part.len() <= VIEW && part.len() > VIEW - 4);
            assert_eq!(part.ends_with("last"), tail);
            assert_eq!(part.starts_with("first"), !tail);
            let shown = shown(&text, &range, &range).unwrap();
            let omitted = text.len() - part.len();
            assert!(shown.contains(part) && shown.contains(&format!("[{omitted} ")));
        }
        let exact = "a".repeat(VIEW);
        assert_eq!(view(Some("shell"), How::Done, &exact), 0..VIEW);
    }

    #[test]
    fn only_a_large_result_recorded_in_part_gets_a_notice() {
        assert_eq!(shown("abcdef", &(1..3), &(1..3)).unwrap(), "bc");
        assert!(shown("abcdef", &(0..6), &(0..9)).is_none());
        let text = "a".repeat(VIEW + 6);
        // Shortened by a handoff of an earlier version.
        assert_eq!(shown(&text, &(0..text.len()), &(0..2)).unwrap(), "aa");
        let middle = shown(&text, &(6..text.len()), &(6..8)).unwrap();
        assert!(middle.starts_with("[6 earlier bytes"));
        assert!(middle.contains(&format!("\naa\n[{} more", VIEW - 2)));
    }
}
