// SPDX-License-Identifier: AGPL-3.0-only
//! Which parts of a finished tool's output a model reads first. A build log
//! that went well shrinks on this computer to its errors, its warnings and both
//! ends. A scorer chooses the lines of other long output, if the host has one.
//!
//! This only names byte ranges or puts paths in another order. The caller keeps
//! the whole text, and without a scorer or its answer the text stays as it was.
mod command;

use crate::{
    catalog::{self, Action, DEFAULT_LIMIT},
    excerpt::{ROOM, choose},
    output::{self, Kind, ends, gaps, lines, show_errors, tokens},
};
use psys_outlets::{Cancel, Focus, Relevance, RelevanceRequest};
use std::{
    ops::{Range, RangeInclusive},
    time::Duration,
};

/// Shorter output is quickly read.
pub const SHORT: usize = 8 * 1024;
/// The most text that is scored at once.
pub const MOST: usize = 256 * 1024;
/// Reading everything is better than waiting longer for advice.
pub const WAIT: Duration = Duration::from_secs(5);
/// A shorter list of paths is read as it is.
pub const PATHS: usize = 50;
/// A longer line, such as JSON without line ends, is judged in pieces.
const LONG: usize = 1024;
/// About the length of such a piece.
const PIECE: usize = 200;
/// What the line in place of a gap costs. It says how to read the gap.
const MARK: usize = 28;

/// Where the text of a tool comes from, as far as its call tells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    Known(Kind),
    /// The words of a file. An edit needs them exactly.
    File,
    /// Output that only a scorer can judge.
    Other,
}

fn source(tool: &str, args: &str) -> Source {
    match tool {
        "shell" => serde_json::from_str::<serde_json::Value>(args)
            .ok()
            .and_then(|args| Some(command::source(args["command"].as_str()?)))
            .unwrap_or(Source::File),
        "grep" => Source::Other,
        "read" if subject(tool, args).is_some() => Source::Other,
        // A tool of an MCP server has the name of its server in front.
        _ if tool.contains("__") => Source::Other,
        _ => Source::File,
    }
}

/// What a `read` of a long file looks for. Without it every line is wanted.
fn subject(tool: &str, args: &str) -> Option<String> {
    if tool != "read" {
        return None;
    }
    match catalog::parse(tool, args) {
        Ok(Action::Read { about, .. }) => about.filter(|about| !about.trim().is_empty()),
        _ => None,
    }
}

/// What the same `read` returns without `about`. A worker reads further for a
/// scorer, so this is for a file that got no scores. `None` if nothing changes.
pub fn ordinary(args: &str, text: &str) -> Option<String> {
    subject("read", args)?;
    let Ok(Action::Read { offset, limit, .. }) = catalog::parse("read", args) else {
        return None;
    };
    let limit = limit.unwrap_or(DEFAULT_LIMIT);
    // A worker that reads further never returns more than a scorer takes.
    if text.len() > MOST {
        return None;
    }
    let end = lines(text).get(limit)?.start;
    let page = format!(
        "{}[next offset: {}]",
        &text[..end],
        offset.saturating_add(limit)
    );
    (page != text).then_some(page)
}

/// The parts of a successful result that a model can do without at first.
/// Nothing leaves this computer without a `scorer`. `None` means that a `read`
/// with a subject got no scores, which is not the same as scores that keep it all.
pub async fn fold(
    scorer: Option<&dyn Relevance>,
    (tool, args): (&str, &str),
    text: &str,
    focus: &Focus,
    cancel: &Cancel,
) -> Option<Vec<Range<usize>>> {
    let kind = source(tool, args);
    let first = match kind {
        Source::File => return Some(Vec::new()),
        // The explanation of a failure can be long, so all of it stays, and no
        // score is asked for that could hide a part of it.
        Source::Known(Kind::Log) if output::failed(text) => {
            return Some(worth(text, output::fold_failed(text)));
        }
        Source::Known(kind) => worth(text, output::fold(kind, false, text)),
        Source::Other => Vec::new(),
    };
    let subject = subject(tool, args);
    let Some(scorer) = scorer else {
        return subject.is_none().then_some(first);
    };
    if subject.is_some() && text.len() > MOST {
        return opening(scorer, (tool, args), text, focus, cancel).await;
    }
    let left = psys_types::output::kept(&(0..text.len()), &first);
    if left < SHORT || !matches!(kind, Source::Other | Source::Known(Kind::Log)) {
        // Many short lines can be more than an ordinary page of a file.
        return ordinary(args, text)
            .filter(|_| subject.is_some())
            .is_none()
            .then_some(first);
    }
    let asked = Asked::of(text, &first, kind != Source::Other);
    if left <= MOST {
        let mut focus = focus.clone();
        let probe = match &subject {
            Some(about) => {
                focus.intent.clone_from(about);
                format!(
                    "The reader wants to know: {about}\nDoes this line of the file help to answer that?"
                )
            }
            None => "Does the reader need this line of the output for the task?".into(),
        };
        let request = RelevanceRequest {
            focus,
            source: format!("{tool} {}", clip(args, 400)),
            items: asked.texts(text),
            probe,
        };
        if let Some(scores) = scores(scorer, &request, cancel).await {
            return Some(asked.fold(text, &scores, ROOM..=2 * ROOM, kind != Source::Other));
        }
    }
    if subject.is_some() {
        return None;
    }
    // A request cannot carry all of it anyway. Both ends say more than one.
    if left > psys_types::output::VIEW {
        let room = (asked.size / 5).clamp(SHORT / 2, psys_types::output::VIEW * 2 / 3);
        return Some(asked.fold(text, &by_place(asked.items.len()), room..=room, true));
    }
    Some(first)
}

/// An ordinary page of a file can be longer than a scorer takes. Its opening is
/// scored, and the rest is left out up to the last line, which says where to go
/// on. Without scores the page stays as it is.
async fn opening(
    scorer: &dyn Relevance,
    call: (&str, &str),
    text: &str,
    focus: &Focus,
    cancel: &Cancel,
) -> Option<Vec<Range<usize>>> {
    let end = text[..text.floor_char_boundary(MOST)].rfind('\n')? + 1;
    let part = Box::pin(fold(Some(scorer), call, &text[..end], focus, cancel));
    let mut gaps = part.await?;
    let last = lines(text).pop()?.start;
    if last > end {
        // Two gaps never touch.
        let from = gaps
            .pop_if(|gap| gap.end == end)
            .map_or(end, |gap| gap.start);
        gaps.push(from..last);
    }
    Some(gaps)
}

/// The paths that `find` listed with the ones that seem to matter first, or
/// nothing if their order should stay.
pub async fn order(
    scorer: &dyn Relevance,
    args: &str,
    text: &str,
    focus: &Focus,
    cancel: &Cancel,
) -> Option<String> {
    let paths: Vec<&str> = text.lines().collect();
    let aimless = [&focus.task, &focus.said, &focus.intent]
        .iter()
        .all(|words| words.trim().is_empty());
    // `find` says at one end that paths are missing. That is no path to move.
    let notice =
        |line: &&&str| line.starts_with("[Partial output") || line.starts_with("[Skipped ");
    let incomplete = paths.first().iter().chain(&paths.last()).any(notice);
    if paths.len() < PATHS || text.len() > MOST || aimless || incomplete {
        return None;
    }
    let request = RelevanceRequest {
        focus: focus.clone(),
        source: format!("find {}", clip(args, 400)),
        items: paths.iter().map(|path| (*path).to_owned()).collect(),
        probe: "The source file that implements this is: `".into(),
    };
    let scores = scores(scorer, &request, cancel).await?;
    let mut order: Vec<usize> = (0..paths.len()).collect();
    order.sort_by(|a, b| scores[*b].total_cmp(&scores[*a]));
    let mut out = String::from(ORDERED);
    for at in order {
        out.push_str(paths[at]);
        out.push('\n');
    }
    Some(out)
}

/// Stands before paths that are not in the order the tool promises.
pub const ORDERED: &str = "[All paths found, those likely to matter first]\n";

async fn scores(
    scorer: &dyn Relevance,
    request: &RelevanceRequest,
    cancel: &Cancel,
) -> Option<Vec<f32>> {
    let answer = tokio::time::timeout(WAIT, scorer.score(request, cancel)).await;
    psys_outlets::relevance::scored(answer.ok()??, request.items.len())
}

/// Scores without a scorer: the nearer to an end, the higher.
fn by_place(count: usize) -> Vec<f32> {
    let score = |at: usize| 1.0 - at.min(count - 1 - at) as f32 / count as f32;
    (0..count).map(score).collect()
}

/// Whole lines, and the pieces of a line that is too long to choose or drop.
fn pieces(text: &str) -> Vec<Range<usize>> {
    let mut all = Vec::new();
    for line in lines(text) {
        if line.len() <= LONG {
            all.push(line);
            continue;
        }
        let mut from = line.start;
        for (at, c) in text[line.clone()].char_indices() {
            let end = line.start + at + c.len_utf8();
            let ends = matches!(c, ',' | ';' | '}' | ' ') && end - from >= PIECE;
            if ends || end - from >= 2 * PIECE {
                all.push(from..end);
                from = end;
            }
        }
        if from < line.end {
            all.push(from..line.end);
        }
    }
    all
}

/// The lines of a text that are worth a score.
struct Asked {
    lines: Vec<Range<usize>>,
    /// Both ends of the text, as lines and as pieces.
    ends: Vec<bool>,
    /// Errors with the explanation around them.
    errors: Vec<bool>,
    /// Lines that an earlier look has already left out.
    out: Vec<bool>,
    items: Vec<usize>,
    /// Bytes in the items.
    size: usize,
}

impl Asked {
    fn of(text: &str, left_out: &[Range<usize>], log: bool) -> Self {
        let lines = pieces(text);
        let mut both = ends(lines.len());
        // A long line at an end must not take the place of the short ones there.
        let whole = output::lines(text);
        for (line, end) in whole.iter().zip(ends(whole.len())) {
            if end && let Ok(at) = lines.binary_search_by_key(&line.start, |line| line.start) {
                both[at] |= lines[at] == *line;
            }
        }
        let mut errors = vec![false; lines.len()];
        if log {
            // A long warning is one message, so all its pieces stay.
            let mut marked = vec![false; whole.len()];
            show_errors(text, &whole, &mut marked);
            for (line, error) in lines.iter().zip(&mut errors) {
                *error = marked[whole.partition_point(|whole| whole.end <= line.start)];
            }
        } else {
            show_errors(text, &lines, &mut errors);
        }
        let gone = |line: &Range<usize>| {
            let next = left_out.partition_point(|gap| gap.end <= line.start);
            left_out
                .get(next)
                .is_some_and(|gap| gap.start <= line.start)
        };
        let out: Vec<bool> = lines.iter().map(gone).collect();
        let items: Vec<usize> = (0..lines.len())
            .filter(|at| !out[*at] && !text[lines[*at].clone()].trim().is_empty())
            .collect();
        let size = items.iter().map(|at| lines[*at].len()).sum();
        Self {
            lines,
            ends: both,
            errors,
            out,
            items,
            size,
        }
    }

    fn texts(&self, text: &str) -> Vec<String> {
        let line = |at: &usize| text[self.lines[*at].clone()].trim_end().to_owned();
        self.items.iter().map(line).collect()
    }

    /// Leave out the lines with the lowest scores. Both ends stay, and so does
    /// every error of a log. In other output the word can stand on any line, so
    /// there errors stay only while they fit in the same room once more.
    fn fold(
        &self,
        text: &str,
        scores: &[f32],
        room: RangeInclusive<usize>,
        log: bool,
    ) -> Vec<Range<usize>> {
        let mut shown = choose(text, &self.lines, &self.items, scores, room.clone());
        for (shown, out) in shown.iter_mut().zip(&self.out) {
            *shown &= !out;
        }
        for (shown, end) in shown.iter_mut().zip(&self.ends) {
            *shown |= end;
        }
        let marked = self
            .lines
            .iter()
            .zip(&self.errors)
            .filter(|(_, error)| **error);
        if log || marked.map(|(line, _)| line.len()).sum::<usize>() <= *room.start() {
            for (shown, error) in shown.iter_mut().zip(&self.errors) {
                *shown |= error;
            }
        }
        worth(text, gaps(text, &self.lines, shown))
    }
}

/// Only the gaps that save more than the lines in their place cost.
fn worth(text: &str, mut gaps: Vec<Range<usize>>) -> Vec<Range<usize>> {
    let saved = |gap: &Range<usize>| tokens(&text[gap.clone()]).saturating_sub(MARK);
    gaps.retain(|gap| saved(gap) > 0);
    if gaps.iter().map(saved).sum::<usize>() < output::LEAST_SAVED {
        gaps.clear();
    }
    gaps
}

fn clip(text: &str, most: usize) -> &str {
    &text[..text.floor_char_boundary(most)]
}

#[cfg(test)]
mod tests;
