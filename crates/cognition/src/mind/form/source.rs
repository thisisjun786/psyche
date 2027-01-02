// SPDX-License-Identifier: AGPL-3.0-only
//! What an extraction request shows of each original line. Filtering changes
//! only the request. The original stays the source, range and dependency.
use crate::mind::{claim::Ref, ports::Said};
use std::{borrow::Cow, collections::HashMap, str::FromStr, sync::Arc};

/// Which original lines the extraction model reads. Every line stays
/// searchable, whatever is chosen here.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExtractSourceFilter {
    /// Every line in full except what tools printed. A lookup, such as a
    /// search, a listing or a file, is left out. Any other tool shows one line:
    /// what it was asked to do and what came of it. The rest is no memory. What
    /// mattered in it stands in the words and actions around it. A long paste of
    /// nothing but log lines and numbers is left out as well.
    #[default]
    WithoutLookups,
    /// Every line in full.
    All,
    /// Like `WithoutLookups`, with the agent's own replies shortened to about
    /// 40 tokens. The end of a reply is kept as well as its opening,
    /// so that "yes, do that" still has something to refer to.
    PersonAndActions,
    /// Only what the person said. Actions, replies and other speakers are left out.
    PersonOnly,
    /// No extraction. Recall relies on the originals and on `Remember`.
    None,
}

impl ExtractSourceFilter {
    pub const EVERY: [Self; 5] = [
        Self::WithoutLookups,
        Self::All,
        Self::PersonAndActions,
        Self::PersonOnly,
        Self::None,
    ];

    /// The stable name used in settings and in extraction step keys.
    pub fn name(self) -> &'static str {
        match self {
            Self::WithoutLookups => "without_lookups",
            Self::All => "all",
            Self::PersonAndActions => "person_and_actions",
            Self::PersonOnly => "person_only",
            Self::None => "none",
        }
    }
}

impl FromStr for ExtractSourceFilter {
    type Err = &'static str;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        Self::EVERY
            .into_iter()
            .find(|filter| filter.name() == name)
            .ok_or("must be without_lookups, all, person_and_actions, person_only or none")
    }
}

/// The estimated size of one character in quarter tokens, with JSON escapes.
pub(super) fn weight(c: char) -> usize {
    match c {
        '"' | '\\' | '\n' | '\r' | '\t' => 2,
        '\0'..='\x1f' => 6,
        c if c.is_ascii() => 1,
        _ => 4,
    }
}

/// What one character costs in a request at most, in quarter tokens. Models
/// divide text in different ways, so this follows the dense ones: words of Latin
/// letters take about four letters for a token, numbers and signs two, and a
/// Korean or Chinese character can take two tokens. A batch that is a little
/// smaller is cheap, and one that exceeds the limit is not.
pub(super) fn charge(c: char) -> usize {
    match c {
        '"' | '\\' | '\n' | '\r' | '\t' => 4,
        '\0'..='\x1f' => 16,
        ' ' | 'a'..='z' | 'A'..='Z' => 1,
        c if c.is_ascii() => 2,
        c => 2 + 2 * c.len_utf8(),
    }
}

pub(super) fn cost(text: &str) -> usize {
    text.chars().map(charge).sum()
}

/// Shorter text is always read. A single number can be an answer.
const NOISE: usize = 1024;

/// Whether a long text has nothing but log lines and rows of numbers, such as a
/// pasted server log or a hex dump. One sentence among them keeps all of it.
fn noise(text: &str) -> bool {
    fn logged(line: &str) -> bool {
        const LEVELS: [&str; 7] = [
            "TRACE", "DEBUG", "INFO", "WARN", "WARNING", "ERROR", "FATAL",
        ];
        fn bare(word: &str) -> &str {
            word.trim_matches(|c: char| !c.is_alphanumeric())
        }
        // A date or a clock, as in `[2027-01-02` or `10:00:01,123`.
        fn stamp(word: &str) -> bool {
            let word = bare(word);
            word.starts_with(|c: char| c.is_ascii_digit())
                && word.contains([':', '-', '/'])
                && word.is_ascii()
        }
        let words: Vec<_> = line.split_whitespace().take(6).collect();
        // A sentence can name a level and a number. It does not open with the
        // time and the level of an entry.
        match words.iter().position(|word| LEVELS.contains(&bare(word))) {
            Some(0) => words.get(1).is_some_and(|word| stamp(word)),
            Some(_) => stamp(words[0]),
            None => false,
        }
    }
    fn numbers(line: &str) -> bool {
        let (mut letters, mut all) = (0, 0);
        for word in line.split(|c: char| c.is_whitespace() || ",;|".contains(c)) {
            let count = word.chars().count();
            all += count;
            // Letters of a hash or an address are no words. A script without
            // spaces can have a whole sentence around one number.
            if !word.is_ascii() || !word.contains(|c: char| c.is_ascii_digit()) {
                letters += word.chars().filter(|c| c.is_alphabetic()).count();
            }
        }
        line.contains(|c: char| c.is_ascii_digit()) && letters * 10 <= all
    }
    text.len() >= NOISE
        && text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .all(|line| logged(line) || numbers(line))
}

pub(super) fn size(text: &str) -> usize {
    text.chars().map(weight).sum()
}

/// About 40 tokens, in the units of `weight`.
pub(super) const REPLY: usize = 40 * 4;
const CUT: &str = " […] ";
/// About 50 tokens for what a tool was asked, and as much for what came of it.
const ACT: usize = 50 * 4;

/// The byte length of the longest prefix of `chars` within `limit`.
fn fit(chars: impl Iterator<Item = char>, limit: usize) -> usize {
    let mut used = 0;
    chars
        .take_while(|&c| {
            used += weight(c);
            used <= limit
        })
        .map(char::len_utf8)
        .sum()
}

/// The opening and the end of a long reply, verbatim, around one mark.
fn shorten(text: &str) -> Cow<'_, str> {
    if size(text) <= REPLY {
        return text.into();
    }
    let text = text.trim();
    if size(text) <= REPLY {
        return text.into();
    }
    let half = (REPLY - size(CUT)) / 2;
    let mut head = &text[..fit(text.chars(), half)];
    let mut tail = &text[text.len() - fit(text.chars().rev(), half)..];
    // Prefer whole words, unless that gives up most of the space, as it
    // would for a long address or a script without spaces.
    if !text[head.len()..].starts_with(char::is_whitespace)
        && let Some(i) = head.rfind(char::is_whitespace)
        && i >= head.len() / 2
    {
        head = &head[..i];
    }
    if !text[..text.len() - tail.len()].ends_with(char::is_whitespace)
        && let Some(i) = tail.find(char::is_whitespace)
        && i <= tail.len() / 2
    {
        tail = &tail[i..];
    }
    format!("{}{CUT}{}", head.trim_end(), tail.trim_start()).into()
}

/// Whether an output line only lists something that a build or an install
/// generated: a path alone, or a path in front of a match, as in
/// `target/debug/build/x.rs:3:use y`. A message that names one is kept, since
/// it can hold the cause of a failure.
fn generated(line: &str) -> bool {
    const FOLDERS: [&str; 5] = [
        "target/debug/",
        "target/release/",
        "node_modules/",
        "__pycache__/",
        ".git/objects/",
    ];
    let line = line.trim();
    let path = match line.split_once(':') {
        Some((path, rest)) if rest.starts_with(|c: char| c.is_ascii_digit()) => path,
        _ => line,
    };
    if path.contains(char::is_whitespace) {
        return false;
    }
    FOLDERS.iter().any(|folder| {
        path.match_indices(folder)
            .any(|(at, _)| at == 0 || path[..at].ends_with('/'))
    })
}

fn without_generated(text: &str) -> Cow<'_, str> {
    if !text.lines().any(generated) {
        return text.into();
    }
    let kept = text.split_inclusive('\n').filter(|line| !generated(line));
    kept.collect::<String>().into()
}

/// What each tool call was asked to do, by the line with its result.
pub(crate) type Acts = HashMap<Ref, String>;

/// The first words of a text in one line, and a mark if there was more.
fn start(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let end = fit(line.chars(), ACT);
    if end == line.len() {
        line
    } else {
        format!("{}…", line[..end].trim_end())
    }
}

/// What a tool result came to. A short one says it itself. Of a long one only
/// the line that names a failure counts, or the last one, where a build or a
/// test run sums up. A command that ended badly still counts as done for the
/// host, so its status is part of the answer.
fn conclusion(text: &str, failed: bool) -> String {
    const STATUS: &str = "[exit status: ";
    let (text, status) = match text.trim().rsplit_once(STATUS) {
        Some((text, end)) if !end.contains('\n') => (text, end.trim_end_matches(']')),
        _ => (text, "0"),
    };
    let failed = failed || status != "0";
    let text = text.trim();
    let came = if size(text) <= REPLY {
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    } else {
        let mut lines = text
            .lines()
            .map(str::trim)
            .filter(|line| line.contains(char::is_alphanumeric))
            .filter(|line| !line.starts_with("[pipeline exit statuses: "));
        let fails = |line: &&str| {
            let line = line.to_lowercase();
            ["error", "fail", "panic", "오류", "실패"]
                .iter()
                .any(|word| line.contains(word))
        };
        let named = failed.then(|| lines.clone().rfind(fails)).flatten();
        named
            .or_else(|| lines.next_back())
            .map_or_else(String::new, start)
    };
    if status == "0" {
        came
    } else {
        format!("{came} (failed, exit status {status})")
            .trim_start()
            .into()
    }
}

/// A filter bound to the agent whose replies it shortens.
#[derive(Clone, Default)]
pub(crate) struct Lens {
    pub filter: ExtractSourceFilter,
    agent: Arc<str>,
    acts: Arc<Acts>,
}

impl Lens {
    pub fn new(filter: ExtractSourceFilter, agent: &str) -> Self {
        Self {
            filter,
            agent: agent.into(),
            acts: Arc::default(),
        }
    }

    /// Whose replies these are. Empty if nobody said.
    pub fn agent(&self) -> &str {
        &self.agent
    }

    /// The same filter for lines whose tools were asked to do `acts`.
    pub fn with(&self, acts: Acts) -> Self {
        Self {
            acts: Arc::new(acts),
            ..self.clone()
        }
    }

    pub fn shows(&self, row: &Said) -> bool {
        match self.filter {
            // A result of nothing but listed build output says nothing either.
            ExtractSourceFilter::WithoutLookups | ExtractSourceFilter::PersonAndActions => {
                !row.lookup()
                    && (row.action() || !noise(&row.text))
                    && !(row.action()
                        && !row.text.trim().is_empty()
                        && row.text.lines().all(generated))
            }
            ExtractSourceFilter::All => true,
            ExtractSourceFilter::PersonOnly => row.person,
            ExtractSourceFilter::None => false,
        }
    }

    /// `text` is the line, or the part of it that this request covers.
    pub fn text<'a>(&self, row: &Said, text: &'a str) -> Cow<'a, str> {
        if self.filter == ExtractSourceFilter::PersonAndActions && row.by_agent(&self.agent) {
            shorten(text)
        } else if self.sums_up(row) {
            self.outcome(row, text).into()
        } else {
            text.into()
        }
    }

    /// One line for what a tool did and what came of it. The whole result stays
    /// searchable, and the conclusions that somebody draws from it are in what
    /// is said next.
    fn outcome(&self, row: &Said, text: &str) -> String {
        let failed = !row.speaker.ends_with(":Done");
        let came = conclusion(&without_generated(text), failed);
        match self.acts.get(&row.source).map(|asked| start(asked)) {
            Some(asked) if !asked.is_empty() && !came.is_empty() => format!("{asked} → {came}"),
            Some(asked) if came.is_empty() => asked,
            _ => came,
        }
    }

    /// Whether a request shows one line for this result, however long it is.
    fn sums_up(&self, row: &Said) -> bool {
        self.filter != ExtractSourceFilter::All && row.action()
    }
}
