// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Find where a person's own words name a detail and where its value ends.
//! When the end is not certain, ask instead of guessing.
use super::{ASK, Kind, identifier, work};
use std::ops::Range;

/// Blank out quoted examples, including punctuation that would otherwise
/// begin another command. Byte offsets stay the same.
pub(super) fn opaque(text: &str) -> String {
    let mut closing = None;
    let mut out = String::with_capacity(text.len());
    for (at, c) in text.char_indices() {
        let apostrophe = c == '\''
            && text[..at].ends_with(char::is_alphanumeric)
            && text[at + 1..].starts_with(char::is_alphanumeric);
        if let Some(end) = closing {
            if c == end && !apostrophe {
                closing = None;
                out.push(c);
            } else {
                out.extend(std::iter::repeat_n('_', c.len_utf8()));
            }
            continue;
        }
        closing = match c {
            '"' | '`' => Some(c),
            '\'' if !apostrophe => Some(c),
            '\u{201c}' => Some('\u{201d}'),
            '\u{2018}' => Some('\''),
            '\u{300c}' => Some('\u{300d}'),
            _ => None,
        };
        out.push(c);
    }
    out
}

fn opens(direct: &str, at: usize) -> Option<Range<usize>> {
    let c = direct[at..].chars().next()?;
    if !matches!(c, '"' | '`' | '\'' | '\u{201c}' | '\u{2018}' | '\u{300c}') {
        return None;
    }
    let start = at + c.len_utf8();
    let len = direct[start..].bytes().take_while(|b| *b == b'_').count();
    (len > 0).then_some(start..start + len)
}

pub(super) fn quoted(direct: &str) -> Vec<Range<usize>> {
    let mut spans: Vec<Range<usize>> = Vec::new();
    for (at, _) in direct.char_indices() {
        if spans.last().is_none_or(|last| at > last.end)
            && let Some(span) = opens(direct, at)
        {
            spans.push(span);
        }
    }
    spans
}

/// A period inside an address or a version does not end a sentence.
pub(super) fn sentence_end(direct: &str, from: usize) -> usize {
    direct[from..]
        .char_indices()
        .find(|&(at, c)| {
            c == '\n'
                || (matches!(c, '.' | '!' | '?' | ';' | '\u{3002}')
                    && direct[from + at + c.len_utf8()..]
                        .chars()
                        .next()
                        .is_none_or(|next| {
                            next.is_whitespace() || "\"'\u{201d})\u{300d}".contains(next)
                        }))
        })
        .map_or(direct.len(), |(at, _)| from + at)
}

/// Skip the words that join a name to its value. Report whether any did.
pub(super) fn separator(lower: &str, after: usize) -> (bool, usize) {
    let start = |at: usize| at + lower[at..].len() - lower[at..].trim_start().len();
    let mut at = start(after);
    let mut joined = false;
    if let Some(particle) = ["\u{b294}", "\u{c740}", "\u{ac00}", "\u{c774}"]
        .iter()
        .find(|p| lower[after..].starts_with(**p))
    {
        at = start(after + particle.len());
        joined = true;
    }
    if let Some(join) = [
        "is now ",
        "is still ",
        "is ",
        "are ",
        "was ",
        "will be ",
        "has changed to ",
        "changed to ",
        "became ",
        "'s ",
        ":",
        "=",
        "#",
    ]
    .iter()
    .find(|p| lower[at..].starts_with(**p))
    {
        at = start(at + join.len());
        joined = true;
    }
    (joined, at)
}

pub(super) struct Declared {
    pub at: usize,
    pub label: String,
}

fn begins(direct: &str, at: usize) -> bool {
    !direct[..at].ends_with(|c: char| c.is_alphanumeric() || c == '_')
}

fn label_at(direct: &str, at: usize, needs_identifier: bool) -> Option<Declared> {
    let end = sentence_end(direct, at);
    let mut words: Vec<&str> = Vec::new();
    let mut from = at;
    while from < end && words.len() <= 4 {
        let rest = &direct[from..end];
        let word = rest
            .split(|c: char| c.is_whitespace() || matches!(c, ':' | '=' | '#' | ','))
            .next()?;
        let value = !words.is_empty()
            && (matches!(word, "is" | "are" | "was")
                || rest.starts_with([':', '=', '#'])
                || (rest.starts_with("will be ")
                    || rest.starts_with("changed to ")
                    || rest.starts_with("has changed to "))
                || (word.contains(|c: char| c.is_ascii_digit())
                    && words.last().is_some_and(|w| identifier(w))));
        if value {
            break;
        }
        if word.is_empty()
            || !word
                .chars()
                .all(|c| c.is_alphanumeric() || "-'/".contains(c))
        {
            return None;
        }
        // A noun can end like a particle. The topic marker comes later then.
        let inside = word.ends_with(['\u{c774}', '\u{ac00}'])
            && rest[word.len()..]
                .split_whitespace()
                .take(3)
                .any(|next| next.ends_with(['\u{c740}', '\u{b294}']));
        let bare = if inside { word } else { korean_label(word) };
        words.push(bare);
        from += word.len();
        if bare.len() < word.len() && !word.is_ascii() {
            // A Korean particle joins the name to its value.
            break;
        }
        from += direct[from..end].len() - direct[from..end].trim_start().len();
        if from >= end {
            return None;
        }
    }
    while words.len() > 1 && matches!(words[0], "new" | "current" | "old") {
        words.remove(0);
    }
    if words.is_empty()
        || words.len() > 4
        || words.iter().any(|w| {
            matches!(
                *w,
                "that"
                    | "it"
                    | "i"
                    | "you"
                    | "and"
                    | "or"
                    | "said"
                    | "the"
                    | "this"
                    | "what"
                    | "if"
                    | "where"
                    | "when"
                    | "why"
                    | "not"
                    | "how"
            )
        })
    {
        return None;
    }
    let last = words[words.len() - 1];
    if (needs_identifier && !identifier(last))
        || (work(last) || work(words[0])) && !identifier(last)
    {
        return None;
    }
    Some(Declared {
        at,
        label: words.join(" "),
    })
}

/// "My X is Y" can use any name. Without an owner, only a word such as
/// "password" shows that a sentence states a personal detail.
pub(super) fn declared(direct: &str) -> Vec<Declared> {
    let owned = |owners: &[&str], identifier| {
        let mut found: Vec<Declared> = owners
            .iter()
            .flat_map(|owner| direct.match_indices(owner))
            .filter(|(at, _)| begins(direct, *at))
            .filter_map(|(at, owner)| label_at(direct, at + owner.len(), identifier))
            .collect();
        found.sort_by_key(|d| d.at);
        found
    };
    let mut found = owned(
        &["my ", "our ", "\u{b0b4} ", "\u{c81c} ", "\u{c6b0}\u{b9ac} "],
        false,
    );
    if found.is_empty() {
        found = owned(&["the "], true);
    }
    if found.is_empty() {
        let mut at = 0;
        for part in direct.split_inclusive(['.', '!', '?', '\n']) {
            let start = at + part.len() - part.trim_start().len();
            at += part.len();
            if start < at {
                found.extend(label_at(direct, start, true));
            }
        }
    }
    found
}

/// Drop the particle that follows a Korean noun.
pub(super) fn korean_label(text: &str) -> &str {
    let text = ["\u{b0b4} ", "\u{c81c} ", "\u{c6b0}\u{b9ac} "]
        .iter()
        .find_map(|p| text.strip_prefix(p))
        .unwrap_or(text);
    [
        "\u{b294}", "\u{c740}", "\u{b97c}", "\u{c744}", "\u{ac00}", "\u{c774}", "\u{b3c4}",
    ]
    .iter()
    .find_map(|p| text.strip_suffix(p))
    .filter(|rest| !rest.is_empty())
    .unwrap_or(text)
}

/// A one-word name such as "name" also appears in ordinary work. It counts
/// only next to its owner or at the start of a sentence.
pub(super) fn names(lower: &str, at: usize, label: &str) -> bool {
    let after = &lower[at + label.len()..];
    if !begins(lower, at) {
        return false;
    }
    if after.starts_with(|c: char| c.is_alphanumeric() && !hangul(c)) {
        return false;
    }
    if label.contains(' ') {
        return true;
    }
    let before = lower[..at].trim_end();
    let before = ["new", "current", "old", "other", "second"]
        .iter()
        .find_map(|p| before.strip_suffix(p))
        .unwrap_or(before)
        .trim_end();
    before.is_empty()
        || before.ends_with(['.', '!', '?', ';', '\n'])
        || lower[..at].ends_with('\n')
        || ["my", "our", "\u{b0b4}", "\u{c81c}", "\u{c6b0}\u{b9ac}"]
            .iter()
            .any(|owner| {
                before
                    .strip_suffix(owner)
                    .is_some_and(|b| !b.ends_with(char::is_alphanumeric))
            })
}

fn hangul(c: char) -> bool {
    ('\u{ac00}'..='\u{d7a3}').contains(&c)
}

// Digits after a letter still show the value. Korean particles do too.
fn joined(a: Option<char>, b: Option<char>) -> bool {
    let (Some(a), Some(b)) = (a, b) else {
        return false;
    };
    (a.is_numeric() && b.is_numeric())
        || (a.is_alphabetic() && b.is_alphabetic() && !hangul(a) && !hangul(b))
}

/// Match a value at this offset, ignoring case, and return its length here.
pub(super) fn at(text: &str, at: usize, value: &str, whole: bool) -> Option<usize> {
    let mut rest = text[at..].chars();
    let mut len = 0;
    for expected in value.chars() {
        let c = rest.next()?;
        if c != expected && !c.to_lowercase().eq(expected.to_lowercase()) {
            return None;
        }
        len += c.len_utf8();
    }
    let inside = whole
        && (joined(text[..at].chars().next_back(), value.chars().next())
            || joined(value.chars().next_back(), rest.next()));
    (len > 0 && !inside).then_some(len)
}

fn token(plain: &str, at: usize) -> &str {
    let rest = &plain[at..];
    let end = rest
        .char_indices()
        .find(|&(i, c)| {
            !(c.is_ascii_alphanumeric()
                || (matches!(c, '-' | '/' | ':' | '.' | '_')
                    && rest[i + 1..].starts_with(|n: char| n.is_ascii_alphanumeric())))
        })
        .map_or(rest.len(), |(i, _)| i);
    &rest[..end]
}

/// Read the value that follows a name. `asked` marks a detail this message
/// tells us to leave out, so a missing value cannot be ignored.
pub(super) fn value(
    plain: &str,
    direct: &str,
    lower: &str,
    after: usize,
    kind: &Kind,
    asked: bool,
) -> Result<Option<String>, &'static str> {
    let (joins, start) = separator(lower, after);
    if lower[start..].starts_with("[not kept: ") || lower[after..].starts_with(']') {
        return Ok(None);
    }
    if joins && let Some(span) = opens(direct, start) {
        return Ok(Some(plain[span].to_owned()));
    }
    let word = token(plain, start);
    let digits = word.contains(|c: char| c.is_ascii_digit());
    if !matches!(kind, Kind::Named(_)) || !joins {
        if digits {
            // Do not keep part of a code that has more than one group.
            if plain[start + word.len()..]
                .trim_start_matches(' ')
                .starts_with(|c: char| c.is_ascii_digit())
            {
                return Err(ASK);
            }
            return Ok(Some(word.to_owned()));
        }
        let stated = joins && lower[after..].starts_with(|c: char| !hangul(c));
        return if stated && !matches!(kind, Kind::Named(_)) {
            Err(ASK)
        } else {
            Ok(None)
        };
    }
    // The rule stays in force while people talk about the detail itself.
    let rest = &lower[start..];
    if [
        "\u{ae30}\u{c5b5}",
        "\u{c800}\u{c7a5}",
        "\u{ae30}\u{b85d}",
        "\u{bcf4}\u{ad00}",
        "\u{b0a8}\u{ae30}",
    ]
    .iter()
    .any(|verb| rest.starts_with(verb))
    {
        return Ok(None);
    }
    if !asked
        && [
            "not ",
            "no longer",
            "wrong",
            "lost",
            "missing",
            "the same",
            "what",
            "where",
            "why",
        ]
        .iter()
        .any(|word| rest.starts_with(word))
    {
        return Ok(None);
    }
    let end = sentence_end(direct, start);
    let sentence = &direct[start..end];
    let cut = [
        ", use",
        ", don't",
        ", do not",
        ", never",
        ", please",
        ", but",
        ", so ",
        ", just",
        ", only",
        ", then",
        ", and don't",
        ", and do not",
        ", and use",
        " but ",
        " and don't",
        " and do not",
        " and then",
        " and forget",
        " and use it",
        " so don't",
        " (",
        " - ",
    ]
    .iter()
    .filter_map(|mark| sentence.find(mark))
    .min()
    .unwrap_or(sentence.len());
    let mut value = plain[start..start + cut].trim_end_matches([' ', ',']);
    for ending in [
        "\u{c785}\u{b2c8}\u{b2e4}",
        "\u{c774}\u{c5d0}\u{c694}",
        "\u{c608}\u{c694}",
        "\u{c774}\u{c57c}",
        "\u{c774}\u{ace0}",
        "\u{c57c}",
        "\u{ace0}",
        "\u{c774}\u{b2e4}",
    ] {
        if let Some(stem) = value.strip_suffix(ending)
            && !stem.is_empty()
        {
            value = stem;
            break;
        }
    }
    if value.is_empty() {
        return if asked { Err(ASK) } else { Ok(None) };
    }
    let lower = value.to_ascii_lowercase();
    if value.contains([',', '"', '\n']) || lower.contains(" and ") {
        // One code before other words is certain. A phrase is not.
        return if digits && value[word.len()..].starts_with([',', ' ']) && {
            let rest = value[word.len()..].trim_start();
            rest.starts_with(',') || rest.starts_with("and ")
        } {
            Ok(Some(word.to_owned()))
        } else {
            Err(ASK)
        };
    }
    let last = lower.rsplit(' ').next().unwrap_or_default();
    if direct[start + value.len()..].starts_with('.')
        && !direct[start + value.len() + 1..].trim().is_empty()
        && (matches!(last, "dr" | "mr" | "mrs" | "ms" | "st" | "prof")
            || last.len() == 1 && lower != last)
    {
        return Err(ASK);
    }
    Ok(Some(value.to_owned()))
}
