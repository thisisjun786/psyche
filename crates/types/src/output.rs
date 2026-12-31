// SPDX-License-Identifier: AGPL-3.0-only
//! Bounds on the part of a tool result that a model sees. The journal keeps
//! the whole masked text, so a boundary here never loses or splits a secret.
use crate::{Entry, How, Item, Opening, Shortened};
use alloc::{borrow::Cow, collections::BTreeMap, format, string::String};
use core::ops::Range;

/// The most bytes of one result that a request carries.
pub const VIEW: usize = 48 * 1024;

/// The tool that reads the current session's own record. Its results repeat
/// recorded lines, so neither memory nor another search may take them as new.
pub const LOOK_BACK: &str = "look_back";

/// Stands where withdrawn text was.
pub const WITHDRAWN: &str = "[withdrawn by the user]";

/// Room a shortened view needs for the lines that say what it leaves out.
/// Cutting less than this would make the request longer.
pub const MARK: usize = 256;

/// The end of shell output holds its diagnostics, and an interrupted result
/// ends with its status. Anything else is read from the start.
pub fn keeps_end(tool: Option<&str>, how: How) -> bool {
    tool == Some("shell") || matches!(how, How::Cut | How::Unknown)
}

/// Choose the default view of a masked result.
pub fn view(tool: Option<&str>, how: How, text: &str) -> Range<usize> {
    if text.len() <= VIEW {
        return 0..text.len();
    }
    if keeps_end(tool, how) {
        text.ceil_char_boundary(text.len() - VIEW)..text.len()
    } else {
        0..text.floor_char_boundary(VIEW)
    }
}

/// Narrow `view` to at most `cap` bytes. `recorded` is the view saved with the
/// result. With `end` the last part of it stays, even if an earlier version had
/// kept the start. A view that already fits does not move.
pub fn narrow(
    text: &str,
    recorded: &Range<usize>,
    view: &Range<usize>,
    end: bool,
    cap: usize,
) -> Option<Range<usize>> {
    let part = text.get(view.clone())?;
    if part.len() <= cap {
        return Some(view.clone());
    }
    Some(if end {
        text.get(recorded.clone())?;
        let end = recorded.end;
        text.ceil_char_boundary(end.saturating_sub(cap)).min(end)..end
    } else {
        view.start..view.start + part.floor_char_boundary(cap)
    })
}

/// How the requests of one session show its tool results.
#[derive(Default)]
pub struct Display<'a> {
    views: BTreeMap<u64, &'a Range<usize>>,
    marked: bool,
    look_back: bool,
}

/// Whether this session opened with [`LOOK_BACK`]. A saved session keeps the
/// tools it has, and nothing may promise it one that it lacks.
pub fn looks_back(opening: &Opening) -> bool {
    opening.tools.iter().any(|tool| tool.name == LOOK_BACK)
        && opening.grant.tools.iter().any(|tool| tool == LOOK_BACK)
}

impl<'a> Display<'a> {
    /// `summary` is the handoff in effect.
    pub fn new(opening: Option<&Opening>, summary: Option<&'a Shortened>) -> Self {
        Self {
            views: summary
                .into_iter()
                .flat_map(|s| s.views.iter().map(|(seq, range)| (*seq, range)))
                .collect(),
            marked: summary.is_some_and(|s| s.marked),
            look_back: opening.is_some_and(looks_back),
        }
    }

    /// The exact text that a request carries for this result. `None` without
    /// a result or with a view outside its text.
    pub fn result(&self, item: &'a Item) -> Option<Cow<'a, str>> {
        let (Entry::ToolResult {
            text, view, from, ..
        }
        | Entry::LateTool {
            text, view, from, ..
        }) = &item.event
        else {
            return None;
        };
        let narrowed = self.views.get(&item.seq).copied();
        let range = narrowed.unwrap_or(view);
        // Sessions of earlier versions repeat the exact bytes they have sent.
        // A caller's own view of a small result is sent as chosen.
        if !(self.marked && narrowed.is_some() || self.look_back && text.len() > VIEW) {
            return shown(text, view, range);
        }
        let part = text.get(range.clone())?;
        let (before, after) = (range.start, text.len() - range.end);
        if before == 0 && after == 0 {
            return Some(Cow::Borrowed(part));
        }
        // A repeated line is read again at its source.
        let read = |offset| match (self.look_back, from.is_empty()) {
            (true, true) => format!(
                " Use {LOOK_BACK} with seq {} and offset {offset} to read them.",
                item.seq
            ),
            (true, false) => format!(" Call {LOOK_BACK} again to read them."),
            (false, _) => String::new(),
        };
        let mut out = String::new();
        if before > 0 {
            out = format!("[{before} earlier bytes of output omitted.{}]\n", read(0));
        }
        out.push_str(part);
        if after > 0 {
            out.push_str(&format!(
                "\n[{after} more bytes of output omitted.{}]",
                read(range.end)
            ));
        }
        Some(Cow::Owned(out))
    }
}

/// Text for the model. `recorded` is the view saved with the result and
/// `range` the one in effect, which a later shortening can narrow further.
///
/// Only a large result recorded in part names its omitted bytes. A result
/// recorded whole keeps the exact text of requests sent by earlier versions,
/// and a caller's own view of a small one is sent as chosen.
fn shown<'a>(text: &'a str, recorded: &Range<usize>, range: &Range<usize>) -> Option<Cow<'a, str>> {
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

    #[test]
    fn a_narrowed_view_keeps_its_end_only_where_that_says_more() {
        let text = "앞부분 result 끝 error";
        let whole = 0..text.len();
        let cut = |view: &Range<usize>, end, cap| {
            let range = narrow(text, &whole, view, end, cap).unwrap();
            assert!(range.len() <= cap || range == *view);
            String::from(&text[range])
        };
        assert_eq!(cut(&whole, true, 5), "error");
        assert_eq!(cut(&whole, false, 5), "앞");
        // A boundary inside a character moves inward from either side.
        assert_eq!(cut(&whole, true, 8), " error");
        assert_eq!(cut(&whole, false, 2), "");
        assert_eq!(cut(&whole, true, 0), "");
        // A view that fits stays where it is, whichever end it has.
        assert_eq!(cut(&(0..9), true, 9), "앞부분");
        // One that an earlier version cut at the start turns to the end again.
        assert_eq!(cut(&(0..9), true, 5), "error");
        assert!(narrow(text, &whole, &(1..9), true, 5).is_none());
        assert!(narrow(text, &whole, &(0..999), false, 5).is_none());
    }

    fn result(text: &str, view: Range<usize>, from: &[&str]) -> Item {
        Item {
            seq: 7,
            revision: 1,
            at: crate::At(0),
            run: crate::RunId(1),
            event: Entry::ToolResult {
                id: "call".into(),
                text: text.into(),
                how: How::Done,
                view,
                from: from
                    .iter()
                    .map(|id| crate::SourceRef {
                        id: (*id).into(),
                        revision: 1,
                    })
                    .collect(),
            },
        }
    }

    #[test]
    fn every_result_shown_in_part_says_so_and_names_the_tool_only_where_it_exists() {
        let narrowed = |marked| Shortened {
            cut: 9,
            summary: String::new(),
            from: Default::default(),
            notes: Default::default(),
            anchors: Default::default(),
            reason: String::new(),
            views: [(7, 2..5)].into(),
            marked,
        };
        let shown = |look_back, summary: Option<&Shortened>, item: &Item| {
            let mut display = Display::new(None, summary);
            display.look_back = look_back;
            display.result(item).unwrap().into_owned()
        };
        let item = result("abcdefg", 0..7, &[]);
        // Complete, or chosen by a caller: exactly the text.
        assert_eq!(shown(true, None, &item), "abcdefg");
        assert_eq!(shown(true, None, &result("abcdefg", 1..3, &[])), "bc");
        // What an earlier version recorded keeps its bytes.
        assert_eq!(shown(false, Some(&narrowed(false)), &item), "cde");
        assert_eq!(
            shown(false, Some(&narrowed(true)), &item),
            "[2 earlier bytes of output omitted.]\ncde\n[2 more bytes of output omitted.]"
        );
        assert_eq!(
            shown(true, Some(&narrowed(true)), &item),
            "[2 earlier bytes of output omitted. Use look_back with seq 7 and offset 0 to read \
             them.]\ncde\n[2 more bytes of output omitted. Use look_back with seq 7 and offset 5 \
             to read them.]"
        );
        // A result of the tool itself cannot be read by its number.
        let quoted = shown(
            true,
            Some(&narrowed(true)),
            &result("abcdefg", 0..7, &["line"]),
        );
        assert!(quoted.contains("Call look_back again") && !quoted.contains("seq"));

        let long = "a".repeat(VIEW + 9);
        let item = result(&long, 9..long.len(), &[]);
        assert!(shown(true, None, &item).starts_with(
            "[9 earlier bytes of output omitted. Use look_back with seq 7 and offset 0 to read them.]\na"
        ));
        assert!(shown(false, None, &item).starts_with("[9 earlier bytes of output omitted.]\na"));
        // The longest lines that say so fit in the room kept for them.
        let mut item = result(&long, 9..10, &[]);
        item.seq = u64::MAX;
        assert!(shown(true, None, &item).len() <= 1 + MARK);
    }
}
