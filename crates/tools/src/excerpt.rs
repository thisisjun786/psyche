// SPDX-License-Identifier: AGPL-3.0-only
//! How much of a web page one call returns: one page of whole lines or, for a
//! reader who said what it is about, the lines that matter for that. The worker
//! reads the page and the host scores its lines, so the worker needs no key.
use crate::output::{ends, gaps, lines, without};
use psys_outlets::{Cancel, Focus, Relevance, RelevanceRequest};
use std::{
    ops::{Range, RangeInclusive},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, RecvTimeoutError},
    },
    time::{Duration, Instant},
};
use tokio::runtime::Handle;

/// Text of one page of a document. It fits whole in a model's view.
pub const PAGE: usize = 40 * 1024;
/// The worker of a `web_fetch` or a `read` with this variable returns the text
/// up to [`MOST`] bytes if the call says what it is about. The host then cuts it.
pub const LONG: &str = "PSYCHE_LONG_TEXT";
/// The most text of one page or file that is scored.
pub const MOST: usize = 256 * 1024;
/// Shorter text is quickly read.
const SHORT: usize = 8 * 1024;
/// Text that a scorer chose. In the measured pages and listings the answer was
/// among the best three lines, so this holds it with room for a second one.
pub(crate) const ROOM: usize = 6 * 1024;
/// A line with this score is part of the answer more often than not.
const HOT: f32 = 0.2;
/// Reading the page in order is better than waiting longer for advice.
const WAIT: Duration = Duration::from_secs(6);
/// Look this often whether the call was stopped.
const TICK: Duration = Duration::from_millis(50);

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

fn ending(rest: Rest) -> String {
    match rest {
        Rest {
            next: Some(next), ..
        } => format!("[More text. Next offset: {next}]\n"),
        Rest { cut: true, .. } => "[The rest of this large document was not read.]\n".into(),
        Rest { .. } => String::new(),
    }
}

const NOTE: &str = "\n[psyche: page text goes on at ";

/// The worker leaves this for the host behind a long text.
pub fn note(rest: Rest) -> String {
    let next = rest.next.unwrap_or(0);
    format!("{NOTE}{next}, cut {}]\n", rest.cut)
}

fn noted(text: &str) -> Option<Rest> {
    let (next, cut) = text
        .strip_prefix(NOTE)?
        .strip_suffix("]\n")?
        .split_once(", cut ")?;
    let next: usize = next.parse().ok()?;
    Some(Rest {
        next: (next > 0).then_some(next),
        cut: cut.parse().ok()?,
    })
}

/// One `web_fetch` whose page the host cuts.
pub(crate) struct Reader {
    pub scorer: Arc<dyn Relevance>,
    pub runtime: Handle,
    pub url: String,
    pub about: String,
    pub offset: usize,
}

impl Reader {
    /// Replace what a worker returned, `len` bytes of page and its note, with
    /// what the model gets. Without the note it is no long page.
    pub fn cut(&self, text: &mut String, len: usize, stopped: &AtomicBool) {
        let Some(rest) = text.get(len..).and_then(noted) else {
            return;
        };
        text.truncate(len);
        *text = self
            .excerpt(text, rest, stopped)
            .unwrap_or_else(|| page(text, self.offset, rest));
    }

    fn excerpt(&self, text: &str, rest: Rest, stopped: &AtomicBool) -> Option<String> {
        if text.len() < SHORT {
            return None;
        }
        let lines = lines(text);
        let line = |at: &usize| text[lines[*at].clone()].trim_end();
        let asked: Vec<usize> = (0..lines.len()).filter(|at| !line(at).is_empty()).collect();
        let items = asked.iter().map(|at| line(at).to_owned()).collect();
        let scores = self.scores(items, stopped)?;
        if scores.len() != asked.len() {
            return None;
        }
        let shown = choose(text, &lines, &asked, &scores, ROOM..=ROOM);
        let gaps = gaps(text, &lines, shown);
        if gaps.is_empty() {
            return None;
        }
        let number = |at: usize| self.offset + lines.partition_point(|line| line.start < at);
        let short = without(text, &gaps, |gap: &Range<usize>| {
            format!("[… lines {}-{} …]", number(gap.start), number(gap.end) - 1)
        });
        // An ordinary offset would look like the way to the lines left out.
        let after = match rest.next {
            Some(next) => format!("[Not searched: the text from line {next} on.]\n"),
            None => ending(rest),
        };
        // Lines too long to choose from. Read the page in order instead.
        (short.len() <= PAGE).then(|| {
            format!(
                "[Only the lines that seem to be about your request. To read others, fetch this address without about, with the offset set to a line number.]\n{short}{after}"
            )
        })
    }

    /// The scorer needs the host's runtime. This thread waits for it and lets a
    /// stopped call go at once.
    fn scores(&self, items: Vec<String>, stopped: &AtomicBool) -> Option<Vec<f32>> {
        // The rest of an address can hold what the page's server alone may know.
        let source = self.url.split(['?', '#']).next().unwrap_or_default();
        let request = RelevanceRequest {
            focus: Focus {
                intent: self.about.clone(),
                ..Focus::default()
            },
            source: source.to_owned(),
            items,
            probe: format!(
                "The reader wants to know: {}\nDoes this part of the page help to answer that?",
                self.about
            ),
        };
        let (scorer, cancel) = (self.scorer.clone(), Cancel::default());
        let (send, scores) = mpsc::channel();
        let token = cancel.clone();
        self.runtime.spawn(async move {
            let _ = send.send(scorer.score(&request, &token).await);
        });
        let until = Instant::now() + WAIT;
        loop {
            match scores.recv_timeout(TICK) {
                Ok(scores) => return scores,
                Err(RecvTimeoutError::Timeout)
                    if !stopped.load(Ordering::Acquire) && Instant::now() < until => {}
                Err(_) => {
                    cancel.cancel();
                    return None;
                }
            }
        }
    }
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
