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
    excerpt::{self, ROOM, choose},
    output::{self, Kind, ends, gaps, lines, show_errors, tokens},
    repeat,
};
use psys_outlets::{BoxFuture, Cancel, Focus, Relevance, RelevanceRequest};
use psys_types::{CALL_TOOL, Repeat};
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
        "shell" => {
            let command = serde_json::from_str::<serde_json::Value>(args)
                .ok()
                .and_then(|args| Some(command::source(args["command"].as_str()?)))
                .unwrap_or(Source::File);
            // Whoever says what they look for does not want it word for word.
            match command {
                Source::Known(Kind::Log) => command,
                _ if wish(tool, args).is_some() => Source::Other,
                _ => command,
            }
        }
        "grep" | CALL_TOOL => Source::Other,
        "read" | "web_fetch" if subject(tool, args).is_some() => Source::Other,
        // A tool of an MCP server has the name of its server in front.
        _ if tool.contains("__") => Source::Other,
        _ => Source::File,
    }
}

/// What a `read` of a long file or a `web_fetch` looks for. Without it every
/// line is wanted.
fn subject(tool: &str, args: &str) -> Option<String> {
    matches!(tool, "read" | "web_fetch")
        .then(|| catalog::purpose(args))
        .flatten()
}

/// What any other call wants from its output.
fn wish(tool: &str, args: &str) -> Option<String> {
    matches!(tool, "shell" | "grep" | CALL_TOOL)
        .then(|| catalog::purpose(args))
        .flatten()
}

/// What a call says it looks for. The word can mean something else to the tool
/// of a server, so there it counts only if the runtime, which knows the schema,
/// has made it the intent.
#[must_use]
pub fn asks((tool, args): (&str, &str), focus: &Focus) -> Option<String> {
    subject(tool, args)
        .or_else(|| wish(tool, args))
        .or_else(|| {
            (tool.contains("__"))
                .then(|| catalog::purpose(args))
                .flatten()
                .filter(|about| *about == focus.intent)
        })
}

/// What the same `read` or `web_fetch` returns without `about`. A worker reads
/// further for a scorer, so this is for a text that got no scores. `None` if
/// nothing changes.
pub fn ordinary((tool, args): (&str, &str), text: &str) -> Option<String> {
    subject(tool, args)?;
    // A worker that reads further never returns more than a scorer takes.
    if text.len() > MOST {
        return None;
    }
    let page = match catalog::parse(tool, args).ok()? {
        Action::Read { offset, limit, .. } => {
            let limit = limit.unwrap_or(DEFAULT_LIMIT);
            let end = lines(text).get(limit)?.start;
            let next = offset.saturating_add(limit);
            format!("{}[next offset: {next}]", &text[..end])
        }
        Action::WebFetch { offset, .. } => {
            let (body, rest) = excerpt::ended(text);
            excerpt::page(body, offset, rest)
        }
        _ => return None,
    };
    (page != text).then_some(page)
}

/// What a finished call says about its failure or its tests, to quote it beside
/// a summary. None for the words of a file or a change, which no scorer gets
/// unasked, and for a success of anything but a command.
#[must_use]
pub fn evidence((tool, args): (&str, &str), failed: bool, text: &str) -> Vec<Range<usize>> {
    let ours = match source(tool, args) {
        Source::Known(Kind::Log) => true,
        Source::Other => failed || tool == "shell",
        _ => false,
    };
    if !ours {
        return Vec::new();
    }
    let parts = output::telling(text);
    if parts.is_empty() && failed {
        // The end of a failed call names its reason.
        let all = lines(text);
        let last = all.len().saturating_sub(output::TAIL);
        return (all.get(last).map(|line| line.start..text.len()))
            .into_iter()
            .collect();
    }
    parts
}

/// Lines of this result that an earlier one still shows. Whoever asks for
/// something in a text gets the answer there and not a reference to it, and
/// `find` lists paths in an order of its own.
#[must_use]
pub fn repeats(
    call: (&str, &str),
    text: &str,
    seen: &[repeat::Seen<'_>],
    focus: &Focus,
) -> Vec<Repeat> {
    if call.0 == "find" || asks(call, focus).is_some() {
        return Vec::new();
    }
    repeat::find(text, seen)
}

/// What a scorer learns about the text besides its lines.
fn question((tool, args): (&str, &str), focus: &Focus, items: Vec<String>) -> RelevanceRequest {
    let about = asks((tool, args), focus);
    let part = match tool {
        "web_fetch" => "part of the page",
        "read" => "line of the file",
        _ => "line of the output",
    };
    let probe = match &about {
        Some(about) => {
            format!("The reader wants to know: {about}\nDoes this {part} help to answer that?")
        }
        None => "Does the reader need this line of the output for the task?".into(),
    };
    let mut focus = focus.clone();
    if let Some(about) = about {
        focus.intent = about;
    }
    let mut source = format!("{tool} {}", clip(args, 400));
    if tool == "web_fetch"
        && let Ok(Action::WebFetch { url, .. }) = catalog::parse(tool, args)
    {
        // What the work is about stays here, and so does the rest of the
        // address. It can hold what the page's server alone may know.
        focus = Focus {
            intent: focus.intent,
            ..Focus::default()
        };
        source = url.split(['?', '#']).next().unwrap_or_default().to_owned();
    }
    RelevanceRequest {
        focus,
        source,
        items,
        probe,
    }
}

/// The parts of a successful result that a model can do without at first.
/// Nothing leaves this computer without a `scorer`. `None` means that a `read`
/// or `web_fetch` with a subject got no scores, which is not the same as scores that keep it all.
///
/// What `repeats` names is left out as well. It is not among the result, and no
/// scorer gets it again.
pub async fn fold(
    scorer: Option<&dyn Relevance>,
    call: (&str, &str),
    text: &str,
    repeats: &[Repeat],
    focus: &Focus,
    cancel: &Cancel,
) -> Option<Vec<Range<usize>>> {
    let gaps = chosen(scorer, call, text, repeats, focus, cancel).await?;
    Some(repeat::beside(text, gaps, repeats))
}

async fn chosen(
    scorer: Option<&dyn Relevance>,
    (tool, args): (&str, &str),
    text: &str,
    repeats: &[Repeat],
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
    let mut gone = first.clone();
    gone.extend(repeats.iter().map(|repeat| repeat.range.clone()));
    psys_types::output::fit_gaps(text, &(0..text.len()), &mut gone);
    let left = psys_types::output::kept(&(0..text.len()), &gone);
    if left < SHORT || !matches!(kind, Source::Other | Source::Known(Kind::Log)) {
        // Many short lines can be more than an ordinary page of a file.
        return ordinary((tool, args), text)
            .filter(|_| subject.is_some())
            .is_none()
            .then_some(first);
    }
    let asked = Asked::of(text, &gone, kind != Source::Other);
    if left <= MOST {
        let request = question((tool, args), focus, asked.texts(text));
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
    let part = Box::pin(chosen(Some(scorer), call, &text[..end], &[], focus, cancel));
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
    let ends = [paths.first(), paths.last()];
    let incomplete = ends.into_iter().flatten().any(|line| notice(line));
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

/// `find` says at one end that paths are missing. That is no path.
#[must_use]
pub fn notice(line: &str) -> bool {
    line.starts_with("[Partial output") || line.starts_with("[Skipped ")
}

/// The words of a description that can stand in a file, as far as every form
/// of them is written alike.
#[must_use]
pub fn stems(about: &str) -> Vec<String> {
    const COMMON: [&str; 24] = [
        "the", "and", "for", "that", "this", "with", "from", "into", "where", "which", "what",
        "when", "how", "are", "is", "it", "of", "in", "to", "on", "or", "an", "file", "files",
    ];
    let about = about.to_lowercase();
    let words = about.split(|c: char| !c.is_alphanumeric());
    let mut stems: Vec<String> = words
        .filter(|word| word.chars().count() > 1 && !COMMON.contains(word))
        .map(|word| match word.chars().count() {
            long @ 7.. => word.chars().take((long - 3).max(4)).collect(),
            _ => word.to_owned(),
        })
        .collect();
    stems.sort_unstable();
    stems.dedup();
    stems
}

/// The list of a worker for a host that scores it. Each line is a path and how
/// its file begins.
const CANDIDATES: &str = "[Files that may fit the description, with how each begins]\n";
/// Stands before the paths that fit a description.
pub const DESCRIBED: &str =
    "[Files by how well they fit the description, without hidden and generated ones]\n";
/// Files that are scored. The words of the description put them first.
const SCORED: usize = 1_000;
/// Paths shown at first. A reader opens the first few.
const LIKELY: usize = 30;

/// Files with an excerpt beside their opening, for a closer look at the likeliest.
pub const QUOTED: usize = 40;
/// Files that get that look.
const CLOSER: usize = 8;
/// The list is useful without it.
const CLOSER_WAIT: Duration = Duration::from_secs(3);
/// How sure it has to be to move a file.
const FITS: f32 = 0.7;

/// Reads a part of a few files and says how surely each is the one described.
pub trait Fits: Send + Sync {
    /// A probability for each text, or `None` where it cannot tell.
    fn fits<'a>(
        &'a self,
        about: &'a str,
        texts: &'a [String],
        within: Duration,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Vec<Option<f32>>>;
}

/// Puts the files whose words fit before the others among the likeliest, and the
/// ones that clearly do not fit behind them. None is left out, and without an
/// answer each keeps its place.
async fn verify(
    fits: &dyn Fits,
    about: &str,
    files: &[&str],
    order: &mut [usize],
    cancel: &Cancel,
) {
    let likely = order.len().min(CLOSER);
    if likely < 2 {
        return;
    }
    let text = |at: &usize| {
        let mut parts = files[*at].split('\t');
        let (path, opening) = (parts.next().unwrap_or_default(), parts.next());
        let excerpt = parts.next().map(|part| format!("\n…{part}"));
        format!(
            "{path}: {}{}",
            opening.unwrap_or_default(),
            excerpt.unwrap_or_default()
        )
    };
    let texts: Vec<_> = order[..likely].iter().map(text).collect();
    let answer = tokio::time::timeout(
        CLOSER_WAIT + Duration::from_secs(1),
        fits.fits(about, &texts, CLOSER_WAIT, cancel),
    );
    let Some(answer) = (answer.await.ok()).filter(|answer| answer.len() == likely) else {
        return;
    };
    let place = |yes: &Option<f32>| match yes {
        Some(yes) if *yes >= FITS => 0,
        Some(yes) if *yes <= 1.0 - FITS => 2,
        _ => 1,
    };
    let mut best: Vec<_> = (answer.iter().map(place))
        .zip(order[..likely].iter().copied())
        .collect();
    best.sort_by_key(|(place, _)| *place);
    for (to, (_, at)) in order.iter_mut().zip(best) {
        *to = at;
    }
}

/// What a worker returns for a description: its files with the likeliest first.
/// A `long` list fits in one score and says how each of them begins.
#[must_use]
pub fn candidates(found: &[(usize, &str, String)], notices: &[&str], long: bool) -> String {
    let mut out = String::from(if long { CANDIDATES } else { DESCRIBED });
    for (at, (_, path, opening)) in found.iter().enumerate() {
        let opening = if at < SCORED { opening.as_str() } else { "" };
        // Leave room for the notices.
        if long && out.len() + path.len() + opening.len() + 1024 > MOST {
            out.push_str(&format!(
                "[Partial output: {} files with less in common]\n",
                found.len() - at
            ));
            break;
        }
        out.push_str(path);
        if !opening.is_empty() {
            out.push('\t');
            out.push_str(opening);
        }
        out.push('\n');
    }
    for notice in notices {
        out.push_str(notice);
        out.push('\n');
    }
    out
}

/// The files of a `find` that describes them, the likeliest first, and the part
/// of that list which is left out at first. Without a scorer or its answer they
/// stay in the order of the worker. `fits` then reads the likeliest ones more
/// closely. `None` if the text is no such list.
pub async fn files(
    (scorer, fits): (Option<&dyn Relevance>, Option<&dyn Fits>),
    args: &str,
    text: &str,
    focus: &Focus,
    cancel: &Cancel,
) -> Option<(String, Vec<Range<usize>>)> {
    let about = catalog::purpose(args)?;
    let listed = text.strip_prefix(CANDIDATES)?;
    let (notices, files): (Vec<&str>, Vec<&str>) = listed.lines().partition(|line| notice(line));
    let path = |file: &&str| file.split('\t').next().unwrap_or_default().to_owned();
    let asked = files.len().min(SCORED);
    let mut order: Vec<usize> = (0..files.len()).collect();
    if let Some(scorer) = scorer.filter(|_| asked > 1) {
        let request = RelevanceRequest {
            focus: Focus {
                intent: about.clone(),
                ..focus.clone()
            },
            source: format!("find {}", clip(args, 400)),
            items: (files[..asked].iter())
                .map(|file| {
                    let parts: Vec<_> = file.splitn(3, '\t').take(2).collect();
                    parts.join(": ")
                })
                .collect(),
            probe: format!("The reader looks for this file: {about}\nIt is: `"),
        };
        if let Some(scores) = scores(scorer, &request, cancel).await {
            order[..asked].sort_by(|a, b| scores[*b].total_cmp(&scores[*a]));
        }
    }
    if let Some(fits) = fits {
        verify(fits, &about, &files, &mut order, cancel).await;
    }
    let mut out = String::from(DESCRIBED);
    let mut gap = 0..0;
    for (place, at) in order.iter().enumerate() {
        if place == LIKELY {
            gap.start = out.len();
        }
        out.push_str(&path(&files[*at]));
        out.push('\n');
    }
    if gap.start > 0 {
        gap.end = out.len();
    }
    for notice in notices {
        out.push_str(notice);
        out.push('\n');
    }
    let gaps = worth(&out, Vec::from([gap]));
    Some((out, gaps))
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
