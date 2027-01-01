// SPDX-License-Identifier: AGPL-3.0-only
//! Limits on the output a worker returns, and which lines of a long text can be
//! left out. The record masks the whole result and then chooses the part a
//! model sees with `psys_types::output`.
//!
//! Nothing here uses a network or a clock. A fold only names byte ranges to
//! leave out, so whoever applies it still has the whole text.
use regex::Regex;
use std::{ops::Range, sync::LazyLock};

/// Hard limit for retained tool data, before masking.
pub const MAX_BYTES: usize = 8 * 1024 * 1024;
/// The worker of a `read` writes this to its error stream before the unchanged
/// bytes of a picture, document, recording or film.
pub const FILE: &str = "\n[psyche: a file follows]\n";

/// Lines at both ends that every fold keeps. They hold the command's own words
/// about what it does and how it ended.
pub const HEAD: usize = 3;
pub const TAIL: usize = 4;
/// A fold that saves fewer tokens is not worth a second look at the text.
pub const LEAST_SAVED: usize = 100;
/// Text that someone wrote to be read stays whole up to this many tokens.
pub const WHOLE: usize = 12_000;
/// What a line in place of a gap costs.
const MARK: usize = 12;
/// Lines shown before an error, and at most after it.
const BEFORE: usize = 1;
const AFTER: usize = 8;

/// What a text is. Only its caller knows, so nothing here guesses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// What a build or a test run printed.
    Log,
    /// What a child session reports to its parent.
    Report,
    Edit,
    Diff,
    PullRequest,
}

static ERROR: LazyLock<Regex> = LazyLock::new(|| {
    let words = r"(?i:\b(?:errors?|fail(?:s|ed|ure|ures|ing)?|panic(?:s|ked)?|fatal|\w*exception|traceback|abort(?:ed)?|assert\w*|undefined|unresolved|segmentation fault|core dumped|killed|denied|warn(?:ings?)?|cannot|could not|unable to|not found|no such|timed? ?out)\b)";
    let codes = r"\b(?:[A-Z][A-Za-z]*Error|E\d{3,}|TS\d{3,}|FAIL)";
    let others = r"오류|에러|실패|错误|失败|エラー|失敗|✗|✘|✖|✕|❌";
    Regex::new(&format!("{words}|{codes}|{others}")).expect("a fixed expression")
});
static PASSED: LazyLock<Regex> = LazyLock::new(|| {
    let rust = r"test \S.* \.\.\. (?:ok|ignored)";
    let others = r"(?:PASS|ok|✓|✔)\s.*";
    Regex::new(&format!(r"^\s*(?:{rust}|{others})\s*$")).expect("a fixed expression")
});

/// A test that passed or one more package that a build got to. This is stricter
/// than [`PASSED`], because it hides lines next to a failure.
static ROUTINE: LazyLock<Regex> = LazyLock::new(|| {
    let rust = r"test \S.* \.\.\. ok";
    let others = r"(?:PASS|✓|✔) .*|ok\s+(?:\d+(?: - .*)?|\S+\s+(?:[\d.]+s|\(cached\)))";
    let steps = "Compiling|Checking|Downloading|Downloaded|Documenting|Installing|Fresh";
    let cargo = format!(r"(?:{steps}) \S+ v\d\S*(?: \([^()]*\))?");
    Regex::new(&format!(r"^\s*(?:{rust}|{others}|{cargo})\s*$")).expect("a fixed expression")
});

fn is_routine(line: &str) -> bool {
    ROUTINE.is_match(line) && !is_error(line)
}

/// Whether a line of a log can say what went wrong or warns of it. The name of
/// a test that passed may speak of errors all it likes.
#[must_use]
pub fn is_error(line: &str) -> bool {
    ERROR.is_match(line) && !PASSED.is_match(line)
}

static FAILED: LazyLock<Regex> = LazyLock::new(|| {
    let marks = r"^\s*(?:FAIL(?:ED)?\b|--- FAIL|[✗✘✖✕×❌]|error(?:\[\w+\])?:|Traceback )";
    let counts = r"\b[1-9]\d* (?:tests? )?(?:failed|failures?|failing|errors?)\b";
    let others = r"test result: FAILED|\.\.\. FAILED|panicked at|BUILD FAIL|\berror TS\d";
    Regex::new(&format!("{marks}|{counts}|{others}")).expect("a fixed expression")
});

/// Whether a build or a test run says that it failed. The shell can still end
/// well, as in `cargo test; echo done`.
pub(crate) fn failed(log: &str) -> bool {
    log.lines()
        .any(|line| FAILED.is_match(line) && !PASSED.is_match(line))
}

/// How a run of tests or a build sums itself up.
static SUMMARY: LazyLock<Regex> = LazyLock::new(|| {
    let titles = r"^\s*(?:test result:|(?:Tests?|Test Suites|Test Files|Summary)\b.*\d|Finished `|BUILD \w+)";
    let counts = r"^\W*\d+ (?:tests? )?(?:passed|passing|failed|failing)\b";
    Regex::new(&format!("{titles}|{counts}")).expect("a fixed expression")
});

/// The parts of a log that say what went wrong or how it ended, apart from each
/// other and with the most important first: failures with their explanation,
/// then how the run sums itself up, then every other error or warning.
#[must_use]
pub fn telling(log: &str) -> Vec<Range<usize>> {
    let lines = lines(log);
    let line = |at: usize| &log[lines[at].clone()];
    let mut taken = vec![false; lines.len()];
    let mut parts = Vec::new();
    let summary = |line: &str| SUMMARY.is_match(line);
    let failed = |line: &str| FAILED.is_match(line) && !PASSED.is_match(line) && !summary(line);
    let explained = |line: &str| is_error(line) && !summary(line);
    for pass in 0..3 {
        let around = pass != 1;
        for at in 0..lines.len() {
            let wanted = match pass {
                0 => failed(line(at)),
                1 => summary(line(at)),
                _ => explained(line(at)),
            };
            if taken[at] || !wanted {
                continue;
            }
            let mut from = at;
            let mut to = at + 1;
            if around {
                while from > 0 && at - from < BEFORE && !taken[from - 1] {
                    from -= 1;
                }
                // As in `show_errors`, an explanation ends with a blank line.
                while to < lines.len()
                    && to - at <= AFTER
                    && !taken[to]
                    && !line(to).trim().is_empty()
                {
                    to += 1;
                }
            }
            taken[from..to].fill(true);
            parts.push(lines[from].start..lines[to - 1].end);
        }
    }
    parts
}

/// The parts of a failed log that cannot explain the failure: tests that passed
/// and packages that were built. Every other line stays, whatever it says.
pub(crate) fn fold_failed(log: &str) -> Vec<Range<usize>> {
    let lines = lines(log);
    let mut shown = ends(lines.len());
    for (shown, line) in shown.iter_mut().zip(&lines) {
        let line = &log[line.clone()];
        *shown |= !is_routine(line);
    }
    gaps(log, &lines, shown)
}

/// A rough count that is too high for prose rather than too low.
#[must_use]
pub fn tokens(text: &str) -> usize {
    let plain = text.bytes().filter(u8::is_ascii).count();
    plain.div_ceil(4) + (text.chars().count() - plain)
}

/// Every line with its end, so that the ranges cover the whole text.
pub(crate) fn lines(text: &str) -> Vec<Range<usize>> {
    let mut from = 0;
    text.split_inclusive('\n')
        .map(|line| {
            from += line.len();
            from - line.len()..from
        })
        .collect()
}

/// The parts of `text` that a reader who looks for what went wrong can do
/// without: whole lines, in order and apart from each other. Empty if the text
/// should be read whole, as a failed result always is.
#[must_use]
pub fn fold(kind: Kind, failed: bool, text: &str) -> Vec<Range<usize>> {
    if failed || kind != Kind::Log && tokens(text) <= WHOLE {
        return Vec::new();
    }
    let lines = lines(text);
    let mut shown = ends(lines.len());
    if kind != Kind::Log {
        // Keep as much of both ends as a shorter one would have.
        let part = |at: &usize| tokens(&text[lines[*at].clone()]);
        for order in [
            &mut (0..lines.len()) as &mut dyn Iterator<Item = usize>,
            &mut (0..lines.len()).rev(),
        ] {
            let mut left = WHOLE / 2;
            for at in order {
                let Some(rest) = left.checked_sub(part(&at)) else {
                    break;
                };
                left = rest;
                shown[at] = true;
            }
        }
    }
    show_errors(text, &lines, &mut shown);
    gaps(text, &lines, shown)
}

/// Show every error with the explanation around it.
pub(crate) fn show_errors(text: &str, lines: &[Range<usize>], shown: &mut [bool]) {
    let blank = |at: usize| text[lines[at].clone()].trim().is_empty();
    for (at, line) in lines.iter().enumerate() {
        if !is_error(&text[line.clone()]) {
            continue;
        }
        shown[at.saturating_sub(BEFORE)..=at].fill(true);
        // An explanation ends with a blank line.
        let after = (at + 1..lines.len()).take(AFTER);
        for next in after.take_while(|next| !blank(*next)) {
            shown[next] = true;
        }
    }
}

/// The lines that every fold keeps.
pub(crate) fn ends(count: usize) -> Vec<bool> {
    (0..count)
        .map(|at| at < HEAD || at + TAIL >= count)
        .collect()
}

/// The runs of lines that are not shown. A run stays if a mark in its place
/// would be longer, and all of them do if they save too little together.
pub(crate) fn gaps(text: &str, lines: &[Range<usize>], shown: Vec<bool>) -> Vec<Range<usize>> {
    let mut gaps: Vec<Range<usize>> = Vec::new();
    for (line, _) in lines.iter().zip(shown).filter(|(_, shown)| !shown) {
        match gaps.last_mut().filter(|gap| gap.end == line.start) {
            Some(gap) => gap.end = line.end,
            None => gaps.push(line.clone()),
        }
    }
    let saved = |gap: &Range<usize>| tokens(&text[gap.clone()]).saturating_sub(MARK);
    gaps.retain(|gap| saved(gap) > 0);
    if gaps.iter().map(saved).sum::<usize>() < LEAST_SAVED {
        gaps.clear();
    }
    gaps
}

/// The text with `mark` in place of each gap. A mark is a line of its own.
#[must_use]
pub fn without(
    text: &str,
    gaps: &[Range<usize>],
    mark: impl Fn(&Range<usize>) -> String,
) -> String {
    let mut out = String::new();
    let mut from = 0;
    for gap in gaps {
        out.push_str(&text[from..gap.start]);
        out.push_str(&mark(gap));
        out.push('\n');
        from = gap.end;
    }
    out.push_str(&text[from..]);
    out
}

#[cfg(test)]
#[path = "output/tests.rs"]
mod tests;
