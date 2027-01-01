// SPDX-License-Identifier: AGPL-3.0-only
//! What an extraction request shows of each original line. Filtering changes
//! only the request. The original stays the source, range and dependency.
use crate::mind::ports::Said;
use std::{borrow::Cow, str::FromStr, sync::Arc};

/// Which original lines the extraction model reads. Every line stays
/// searchable, whatever is chosen here.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExtractSourceFilter {
    /// Every line in full except what a tool merely looked up, such as a
    /// search, a listing or a file, and the build output that other tools
    /// list. Neither is a memory. What came of it stands in the words and
    /// actions around it.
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

pub(super) fn size(text: &str) -> usize {
    text.chars().map(weight).sum()
}

/// About 40 tokens, in the units of `weight`.
pub(super) const REPLY: usize = 40 * 4;
const CUT: &str = " […] ";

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

/// A filter bound to the agent whose replies it shortens.
#[derive(Clone, Default)]
pub(crate) struct Lens {
    pub filter: ExtractSourceFilter,
    agent: Arc<str>,
}

impl Lens {
    pub fn new(filter: ExtractSourceFilter, agent: &str) -> Self {
        Self {
            filter,
            agent: agent.into(),
        }
    }

    pub fn shows(&self, row: &Said) -> bool {
        match self.filter {
            // A result of nothing but listed build output says nothing either.
            ExtractSourceFilter::WithoutLookups | ExtractSourceFilter::PersonAndActions => {
                !row.lookup()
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
        if self.filter == ExtractSourceFilter::PersonAndActions
            && !row.person
            && *row.speaker == *self.agent
        {
            shorten(text)
        } else if self.filter != ExtractSourceFilter::All && row.action() {
            without_generated(text)
        } else {
            text.into()
        }
    }
}
