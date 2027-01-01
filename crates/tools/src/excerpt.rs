// SPDX-License-Identifier: AGPL-3.0-only
//! How much of a web page one call returns: one page of whole lines or, for a
//! reader who said what it is about, a longer text. The host records all of
//! that and shows the model the lines that matter, so `look_back` reads the
//! rest without another request. The worker needs no key of the scorer.
use crate::output::ends;
use std::ops::{Range, RangeInclusive};

/// Text of one page of a document. It fits whole in a model's view.
pub const PAGE: usize = 40 * 1024;
/// The worker of a `web_fetch` or a `read` with this variable returns the text
/// up to [`MOST`] bytes if the call says what it is about, and that of a `find`
/// describes its candidates. An outline of the host then cuts it.
pub const LONG: &str = "PSYCHE_LONG_TEXT";
/// The most text of one page or file that is scored.
pub const MOST: usize = 256 * 1024;
/// Room in it for the line that says how to go on.
pub const ENDING: usize = 128;
/// Text that a scorer chose. In the measured pages and listings the answer was
/// among the best three lines, so this holds it with room for a second one.
pub(crate) const ROOM: usize = 6 * 1024;
/// A line with this score is part of the answer more often than not.
const HOT: f32 = 0.2;

/// What follows a piece of a document.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rest {
    /// The line to go on from.
    pub next: Option<usize>,
    /// The end of the document was never read.
    pub cut: bool,
}

/// Whole lines of `text` within `limit` bytes. Its first line has the number
/// `first`, and `rest` follows the text itself.
pub fn piece(text: &str, first: usize, limit: usize, rest: Rest) -> (String, Rest) {
    let mut out = String::new();
    for (number, line) in (first..).zip(text.lines()) {
        if out.len() + line.len() + 1 > limit {
            let next = if out.is_empty() {
                out.push_str(&line[..line.floor_char_boundary(limit)]);
                out.push_str("\n[Line cut.]\n");
                number + 1
            } else {
                number
            };
            let next = Some(next);
            return (out, Rest { next, ..rest });
        }
        out.push_str(line);
        out.push('\n');
    }
    (out, rest)
}

/// The same with a last line that says how to go on.
pub fn page(text: &str, first: usize, rest: Rest) -> String {
    let (mut out, rest) = piece(text, first, PAGE, rest);
    out.push_str(&ending(rest));
    out
}

const NEXT: &str = "[More text. Next offset: ";

/// The line after a text that says how to go on, if there is more.
pub fn ending(rest: Rest) -> String {
    match rest {
        Rest {
            next: Some(next), ..
        } => format!("{NEXT}{next}]\n"),
        Rest { cut: true, .. } => "[The rest of this large document was not read.]\n".into(),
        Rest { .. } => String::new(),
    }
}

/// What [`ending`] added to a text, and the text before it.
#[must_use]
pub fn ended(text: &str) -> (&str, Rest) {
    let cut = Rest {
        next: None,
        cut: true,
    };
    if let Some(body) = text.strip_suffix(&ending(cut)) {
        return (body, cut);
    }
    let next = || {
        let (body, next) = text.strip_suffix("]\n")?.rsplit_once(NEXT)?;
        let next = Some(next.parse().ok()?);
        (body.is_empty() || body.ends_with('\n')).then_some((body, Rest { next, cut: false }))
    };
    next().unwrap_or((text, Rest::default()))
}

/// Mark the lines to show in about `room` bytes, the best scores first. The
/// score itself counts and not its place among all scores, because the answer
/// often stands far above the next line. A long line needs a slightly better
/// score, never so much that a paragraph with the answer loses to short lines.
///
/// `room` starts with what the best lines get. Beyond it only lines that score
/// [`HOT`] are added, up to its end: a question for every such line has many.
/// The best line is shown even if it is longer than that, next to the others.
pub(crate) fn choose(
    text: &str,
    lines: &[Range<usize>],
    asked: &[usize],
    scores: &[f32],
    room: RangeInclusive<usize>,
) -> Vec<bool> {
    let mut shown = ends(lines.len());
    let mut worth: Vec<(f32, f32, usize)> = (asked.iter().zip(scores))
        .map(|(&at, score)| {
            let length = text[lines[at].clone()].trim_end().chars().count();
            (score / (length as f32 + 1.0).powf(0.1), *score, at)
        })
        .collect();
    worth.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut heading = None;
    let headings: Vec<_> = (0..lines.len())
        .map(|at| {
            if text[lines[at].clone()].starts_with('#') {
                heading = Some(at);
            }
            heading
        })
        .collect();
    let mut used = 0;
    for (place, (_, score, at)) in worth.into_iter().enumerate() {
        let room = if score >= HOT {
            room.end()
        } else {
            room.start()
        };
        if place == 0 && lines[at].len() > *room {
            shown[at] = true;
            continue;
        }
        // Its neighbours say what it belongs to, and its heading where it is.
        let near = at.saturating_sub(1)..=(at + 1).min(lines.len() - 1);
        let heading = headings[at].filter(|heading| !near.contains(heading));
        let around: Vec<usize> = near.chain(heading).collect();
        for unit in [&around[..], &[at]] {
            let new = unit.iter().filter(|line| !shown[**line]);
            let cost: usize = new.map(|line| lines[*line].len()).sum();
            if used + cost <= *room {
                used += cost;
                unit.iter().for_each(|line| shown[*line] = true);
                break;
            }
        }
    }
    shown
}

#[cfg(test)]
#[path = "excerpt/tests.rs"]
mod tests;
