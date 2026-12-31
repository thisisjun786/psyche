// SPDX-License-Identifier: AGPL-3.0-only
//! How much of a web page one call returns: one page of whole lines or, for a
//! reader who said what it is about, the lines that matter for that. The worker
//! reads the page and the host scores its lines, so the worker needs no key.
use crate::output::{ends, gaps, lines, without};
use psys_outlets::{Cancel, Focus, Relevance, RelevanceRequest};
use std::{
    ops::Range,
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
/// The worker of a `web_fetch` with this variable returns the text up to
/// [`MOST`] bytes. The host then cuts it.
pub const LONG: &str = "PSYCHE_WEB_LONG";
/// The most text of one page that is scored.
pub const MOST: usize = 256 * 1024;
/// Shorter text is quickly read.
const SHORT: usize = 8 * 1024;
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
        // A fifth of a long page answers most questions about it.
        let room = (text.len() / 5).clamp(SHORT / 2, PAGE * 4 / 5);
        let shown = choose(text, &lines, &asked, &scores, room);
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

/// Mark the lines to show in about `room` bytes. A line counts by its place
/// among all scores, and a long one has to earn its room. This is the measure
/// that oh-my-pi uses for tool output.
pub(crate) fn choose(
    text: &str,
    lines: &[Range<usize>],
    asked: &[usize],
    scores: &[f32],
    room: usize,
) -> Vec<bool> {
    let mut shown = ends(lines.len());
    let last = asked.len().saturating_sub(1).max(1) as f32;
    let mut order: Vec<usize> = (0..asked.len()).collect();
    order.sort_by(|a, b| scores[*a].total_cmp(&scores[*b]));
    let mut worth: Vec<(f32, usize)> = (order.iter().enumerate())
        .map(|(place, &item)| {
            let at = asked[item];
            let length = text[lines[at].clone()].trim_end().chars().count();
            (place as f32 / last / (length as f32 + 1.0).powf(0.25), at)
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
    let mut left = room;
    for (_, at) in worth {
        // Its neighbours say what it belongs to, and its heading where it is.
        let near = at.saturating_sub(1)..=(at + 1).min(lines.len() - 1);
        let heading = headings[at].filter(|heading| !near.contains(heading));
        let around: Vec<usize> = near.chain(heading).collect();
        for unit in [&around[..], &[at]] {
            let new = unit.iter().filter(|line| !shown[**line]);
            let cost: usize = new.map(|line| lines[*line].len()).sum();
            if let Some(rest) = left.checked_sub(cost) {
                left = rest;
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
