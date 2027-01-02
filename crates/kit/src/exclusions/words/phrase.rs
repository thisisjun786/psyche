// SPDX-License-Identifier: AGPL-3.0-only
//! Find where a person's own words name a detail and where its value ends.
//! When the end is not certain, report that instead of guessing.
use super::{Kind, Unclear, claims, identifier};
use std::ops::Range;

/// Blank out quoted examples, including punctuation that would otherwise
/// begin another command. Byte offsets stay the same.
pub(super) fn opaque(text: &str) -> String {
    mask_quotes(text).0
}

pub(super) fn mask_quotes(text: &str) -> (String, bool) {
    let mut closing = None;
    let mut escaped = false;
    let mut out = String::with_capacity(text.len());
    for (at, c) in text.char_indices() {
        let apostrophe = c == '\''
            && text[..at].ends_with(char::is_alphanumeric)
            && text[at + 1..].starts_with(char::is_alphanumeric);
        if let Some(end) = closing {
            if c == end && !apostrophe && !escaped {
                closing = None;
                out.push(c);
            } else {
                out.extend(std::iter::repeat_n('_', c.len_utf8()));
            }
            escaped = c == '\\' && !escaped;
            continue;
        }
        closing = match c {
            '"' | '`' => Some(c),
            // "My parents' house" does not open a quotation.
            '\'' if !text[..at].ends_with(char::is_alphanumeric) => Some(c),
            '\u{201c}' => Some('\u{201d}'),
            '\u{2018}' => Some('\''),
            '\u{300c}' => Some('\u{300d}'),
            _ => None,
        };
        out.push(c);
    }
    (out, closing.is_some())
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

const KOREAN_ENDINGS: [&str; 8] = [
    "\u{c785}\u{b2c8}\u{b2e4}",
    "\u{c774}\u{c5d0}\u{c694}",
    "\u{c608}\u{c694}",
    "\u{c774}\u{c57c}",
    "\u{c774}\u{ace0}",
    "\u{c57c}",
    "\u{ace0}",
    "\u{c774}\u{b2e4}",
];

/// A quote inside a word or a doubled quote might be part of the value.
/// Do not accept a prefix or guess where an unfinished quotation ends.
pub(super) fn quoted_value<'a>(
    plain: &'a str,
    direct: &str,
    span: Range<usize>,
) -> Result<&'a str, Unclear> {
    let mut tail = direct[span.end..].chars();
    tail.next().ok_or(Unclear)?;
    let rest = tail.as_str();
    let end = sentence_end(rest, 0);
    let clause = rest[..end].trim_end();
    // A closing quote only delimits one span. The rest of the statement
    // must be a known ending or instruction, never another possible value.
    let clause = KOREAN_ENDINGS
        .iter()
        .find_map(|ending| clause.strip_prefix(ending))
        .unwrap_or(clause);
    if !clause.is_empty()
        && (!clause.starts_with(mark)
            || !quoted(clause).is_empty()
            || !instructs(connected(clause)))
    {
        return Err(Unclear);
    }
    // A list can also continue after a semicolon or on the next line.
    let next = rest[end..]
        .trim_start_matches(|c: char| c.is_whitespace() || ".;!?\u{3002}*-+\u{2022}".contains(c));
    let alternative = CONNECTORS
        .iter()
        .find_map(|word| whole(next, word))
        .unwrap_or(next);
    if opens(alternative.trim_start(), 0).is_some() || whole(next, "or").is_some() {
        return Err(Unclear);
    }
    Ok(&plain[span])
}

const NOT_KEEP: [&str; 5] = [
    "\u{ae30}\u{c5b5}\u{d558}\u{c9c0}",
    "\u{c800}\u{c7a5}\u{d558}\u{c9c0}",
    "\u{ae30}\u{b85d}\u{d558}\u{c9c0}",
    "\u{bcf4}\u{ad00}\u{d558}\u{c9c0}",
    "\u{b0a8}\u{ae30}\u{c9c0}",
];

/// Only a complete instruction separates a subject from a request. A value
/// may itself start with a verb or even part of the negative imperative.
pub(super) fn korean_subject(sentence: &str) -> Option<&str> {
    NOT_KEEP.iter().find_map(|stem| {
        let (subject, tail) = sentence.rsplit_once(stem)?;
        let tail = tail.strip_prefix(' ').unwrap_or(tail);
        let ending = tail
            .strip_prefix("\u{b9c8}")
            .or_else(|| tail.strip_prefix("\u{b9d0}\u{c544}"))?;
        matches!(
            ending,
            "" | "\u{c694}"
                | " \u{c918}"
                | "\u{c918}"
                | "\u{c138}\u{c694}"
                | " \u{c8fc}\u{c138}\u{c694}"
                | "\u{c8fc}\u{c138}\u{c694}"
        )
        .then_some(subject)
    })
}

fn korean_command(clause: &str) -> bool {
    NOT_KEEP.iter().any(|stem| clause.starts_with(stem))
        && korean_subject(clause.trim_end_matches(['.', '!', '?', ';', '\n', ' ', '\u{3002}']))
            == Some("")
}

pub(super) const NEGATIONS: [&str; 4] = ["don't ", "dont ", "do not ", "never "];

/// "I don't want you to keep it" asks for the same thing.
pub(super) const WISHES: [&str; 18] = [
    "don't want you to ",
    "dont want you to ",
    "do not want you to ",
    "don't need to ",
    "dont need to ",
    "do not need to ",
    "no need to ",
    "rather you didn't ",
    "rather you did not ",
    "rather you not ",
    "prefer you didn't ",
    "prefer you not ",
    "prefer that you not ",
    "prefer it if you didn't ",
    "don't need you to ",
    "do not need you to ",
    "can you not ",
    "could you not ",
];

/// A period inside an address or a version does not end a sentence. One that
/// touches the next instruction does.
pub(super) fn sentence_end(direct: &str, from: usize) -> usize {
    direct[from..]
        .char_indices()
        .find(|&(at, c)| {
            let rest = &direct[from + at + c.len_utf8()..];
            matches!(c, '\n' | '\u{3002}')
                || (matches!(c, '.' | '!' | '?' | ';')
                    && (rest.is_empty()
                        || rest.starts_with(|next: char| {
                            next.is_whitespace() || "\"'\u{201d})\u{300d}".contains(next)
                        })
                        || rest.starts_with("please ")
                        || NEGATIONS.iter().any(|p| rest.starts_with(p))))
        })
        .map_or(direct.len(), |(at, _)| from + at)
}

/// Each sentence with its mark, and the offset where it starts.
pub(in crate::exclusions) fn sentences(direct: &str) -> Vec<(usize, &str)> {
    let mut all = Vec::new();
    let mut from = 0;
    while from < direct.len() {
        let end = sentence_end(direct, from);
        let mark = direct[end..].chars().next().map_or(0, char::len_utf8);
        all.push((from, &direct[from..end + mark]));
        from = end + mark;
    }
    all
}

fn whole<'a>(text: &'a str, word: &str) -> Option<&'a str> {
    text.strip_prefix(word)
        .filter(|rest| !rest.starts_with(|c: char| c.is_alphanumeric() || "-_'".contains(c)))
}

const CONNECTORS: [&str; 13] = [
    "and", "but", "so", "just", "please", "then", "also", "ok", "okay", "sorry", "actually",
    "thanks", "only",
];

fn mark(c: char) -> bool {
    c.is_whitespace() || ",\u{ff0c}\u{3002}\u{2014}\u{2013}-():;.!?\"".contains(c)
}

/// Skip punctuation and words such as "and please".
pub(super) fn connected(text: &str) -> &str {
    let mut rest = text.trim_start_matches(mark);
    while let Some(next) = CONNECTORS.iter().find_map(|word| whole(rest, word)) {
        rest = next.trim_start_matches(mark);
    }
    rest
}

/// The same words at the end. Report whether they separate two clauses.
pub(super) fn lead(text: &str) -> (&str, bool) {
    let trimmed = |text: &str| {
        let short = text.trim_end_matches(mark);
        let separate = text[short.len()..].contains(|c: char| !c.is_whitespace() && c != '"');
        (short.len(), separate)
    };
    let (mut end, mut separate) = trimmed(text);
    while let Some(word) = CONNECTORS.iter().find(|word| {
        text[..end]
            .strip_suffix(**word)
            .is_some_and(|rest| !rest.ends_with(|c: char| c.is_alphanumeric() || c == '\''))
    }) {
        // "I just don't keep it" is one clause.
        separate |= matches!(*word, "and" | "but" | "so" | "please" | "then");
        let (next, more) = trimmed(&text[..end - word.len()]);
        end = next;
        separate |= more;
    }
    (&text[..end], separate)
}

/// A clause that tells the core how to treat a value, not part of the value.
fn instructs(clause: &str) -> bool {
    let wish = ["i'd ", "i would ", "i ", "you ", "there's ", "there is "]
        .iter()
        .find_map(|p| clause.strip_prefix(p))
        .unwrap_or(clause);
    WISHES.iter().any(|p| wish.starts_with(p))
        || NEGATIONS.iter().any(|p| clause.starts_with(p))
        || [
            "use it",
            "use this",
            "use that",
            "forget it",
            "forget this",
            "forget that",
        ]
        .iter()
        .any(|p| whole(clause, p).is_some())
        || korean_command(clause)
}

/// Words that carry no statement of their own.
pub(super) fn filler(clause: &str) -> bool {
    let rest = connected(clause);
    rest.is_empty() || instructs(rest)
}

/// Whether a clause adds something to a request not to keep a detail.
pub(super) fn further(clause: &str) -> bool {
    let rest = connected(clause).trim_end_matches(mark);
    if rest.is_empty() {
        return false;
    }
    if let Some(tail) = ["forget it", "forget this", "forget that"]
        .iter()
        .find_map(|p| whole(rest, p))
    {
        // "Forget it use the old image" has no comma.
        return !super::refers(tail);
    }
    let reason = [
        "it",
        "it's",
        "its",
        "that",
        "that's",
        "this",
        "because",
        "since",
        "sorry",
        "please",
        "thanks",
        "thank",
        "never mind",
        "nevermind",
        "my mistake",
        "my bad",
        "i changed my mind",
        "i shouldn't",
        "if",
    ];
    !(super::refused(rest) || instructs(rest) || reason.iter().any(|p| whole(rest, p).is_some()))
}

/// What a program reports under such a name is no detail of a person: an error
/// code, a build number or the address of a server.
pub(super) fn technical(words: &[&str]) -> bool {
    const KEYS: [&str; 24] = [
        "version",
        "url",
        "uri",
        "port",
        "host",
        "hostname",
        "endpoint",
        "path",
        "status",
        "exit",
        "image",
        "tag",
        "hash",
        "checksum",
        "sha",
        "commit",
        "branch",
        "timeout",
        "region",
        "environment",
        "locale",
        "language",
        "framework",
        "runtime",
    ];
    const ABOUT: [&str; 46] = [
        "error", "exit", "status", "http", "https", "response", "return", "result", "signal",
        "version", "build", "release", "port", "line", "row", "column", "page", "issue", "ticket",
        "pr", "request", "commit", "revision", "process", "thread", "job", "task", "batch",
        "chunk", "sequence", "serial", "ip", "ipv4", "ipv6", "mac", "memory", "base", "server",
        "host", "source", "test", "url", "web", "language", "country", "currency",
    ];
    const KOREAN: [&str; 26] = [
        "\u{c624}\u{b958}",
        "\u{c5d0}\u{b7ec}",
        "\u{c885}\u{b8cc}",
        "\u{c0c1}\u{d0dc}",
        "\u{c751}\u{b2f5}",
        "\u{bc84}\u{c804}",
        "\u{be4c}\u{b4dc}",
        "\u{d3ec}\u{d2b8}",
        "\u{c904}",
        "\u{d589}",
        "\u{b77c}\u{c778}",
        "\u{c5f4}",
        "\u{d398}\u{c774}\u{c9c0}",
        "\u{c774}\u{c288}",
        "\u{d2f0}\u{cf13}",
        "\u{c694}\u{ccad}",
        "\u{cee4}\u{bc0b}",
        "\u{d504}\u{b85c}\u{c138}\u{c2a4}",
        "\u{c791}\u{c5c5}",
        "\u{c21c}\u{c11c}",
        "\u{c544}\u{c774}\u{d53c}",
        "\u{ba54}\u{baa8}\u{b9ac}",
        "\u{c11c}\u{bc84}",
        "\u{d638}\u{c2a4}\u{d2b8}",
        "\u{c6f9}",
        "\u{c0ac}\u{c774}\u{d2b8}",
    ];
    let Some((last, before)) = words.split_last() else {
        return false;
    };
    // A password keeps its meaning whatever it opens.
    if matches!(*last, "code" | "number" | "address" | "name") {
        return before.last().is_some_and(|w| ABOUT.contains(w));
    }
    if KEYS.contains(last) {
        return true;
    }
    let noun = ["\u{bc88}\u{d638}", "\u{c8fc}\u{c18c}", "\u{cf54}\u{b4dc}"]
        .iter()
        .find_map(|noun| last.strip_suffix(noun));
    noun.is_some_and(|joined| {
        let about = if joined.is_empty() {
            before.last().copied().unwrap_or_default()
        } else {
            joined
        };
        KOREAN.contains(&about) || ABOUT.contains(&about)
    })
}

/// "My code is slow" in Korean gives no value, unlike "my code is 4417".
pub(super) fn korean_work(noun: &str) -> bool {
    [
        "\u{cf54}\u{b4dc}",
        "\u{be0c}\u{b79c}\u{ce58}",
        "\u{bc84}\u{c804}",
        "\u{c774}\u{bbf8}\u{c9c0}",
        "\u{c124}\u{acc4}",
        "\u{d568}\u{c218}",
        "\u{d14c}\u{c2a4}\u{d2b8}",
        "\u{be4c}\u{b4dc}",
        "\u{ad6c}\u{d604}",
        "\u{bc29}\u{bc95}",
        "\u{cd08}\u{c548}",
        "\u{bb38}\u{c11c}",
        "\u{cee4}\u{bc0b}",
        "\u{c2a4}\u{d06c}\u{b9bd}\u{d2b8}",
        "\u{c11c}\u{bc84}",
        "\u{ce90}\u{c2dc}",
        "\u{d30c}\u{c77c}",
        "\u{acb0}\u{acfc}",
        "\u{c0ac}\u{c6a9}\u{c790}",
    ]
    .contains(&noun)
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
    /// Where the last word of the name starts.
    pub last: usize,
}

fn begins(direct: &str, at: usize) -> bool {
    !direct[..at].ends_with(|c: char| c.is_alphanumeric() || c == '_')
}

fn label_at(direct: &str, at: usize, needs_identifier: bool) -> Option<Declared> {
    let end = sentence_end(direct, at);
    let mut words: Vec<&str> = Vec::new();
    let mut from = at;
    let mut start = at;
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
        start = from;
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
    // "My port is 3000, don't keep it" says that the port is the detail.
    if needs_identifier && technical(&words)
        || korean_work(last) && !direct[from..end].contains(|c: char| c.is_ascii_digit())
    {
        return None;
    }
    if (needs_identifier && !identifier(last))
        || (claims::work_word(last) || claims::work_word(words[0])) && !identifier(last)
    {
        return None;
    }
    Some(Declared {
        at,
        label: words.join(" "),
        last: start,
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
        for (at, sentence) in sentences(direct) {
            let start = at + sentence.len() - sentence.trim_start().len();
            if start < at + sentence.len() {
                found.extend(label_at(direct, start, true));
            }
        }
    }
    found
}

/// Where "the code is ..." and similar names start before this offset.
pub(super) fn theirs(direct: &str, until: usize) -> Vec<Declared> {
    direct
        .match_indices("the ")
        .map(|(at, owner)| (at, at + owner.len()))
        .filter(|&(at, start)| start < until && begins(direct, at))
        .filter_map(|(_, start)| label_at(direct, start, true))
        .collect()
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
        || [
            "my",
            "our",
            "the",
            "\u{b0b4}",
            "\u{c81c}",
            "\u{c6b0}\u{b9ac}",
        ]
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

/// Match a whole value at this offset, ignoring case and the kind of
/// apostrophe. Return its length here.
pub(super) fn at(text: &str, at: usize, value: &str) -> Option<usize> {
    let mut rest = text[at..].chars();
    let mut len = 0;
    for expected in value.chars() {
        let c = rest.next()?;
        let straight = |c| if c == '\u{2019}' { '\'' } else { c };
        if straight(c) != straight(expected) && !c.to_lowercase().eq(expected.to_lowercase()) {
            return None;
        }
        len += c.len_utf8();
    }
    let inside = joined(text[..at].chars().next_back(), value.chars().next())
        || joined(value.chars().next_back(), rest.next());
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

/// Another group or a second code follows. A clock time does not count.
fn continues(rest: &str) -> bool {
    let rest = rest.trim_start_matches(|c: char| mark(c) || c == '/' || c == '&');
    let next = ["and ", "or ", "to "]
        .iter()
        .find_map(|p| rest.strip_prefix(p))
        .unwrap_or(rest)
        .trim_start();
    let next = token(next, 0);
    next.contains(|c: char| c.is_ascii_digit()) && !next.contains(':')
}

/// A statement whose value has no certain end, with any alternatives that
/// continue it in the next sentence, as in `"foo"; or "bar"`.
pub(super) fn statement(direct: &str, start: usize) -> Range<usize> {
    let mut end = sentence_end(direct, start);
    loop {
        let rest = direct[end..].trim_start_matches(|c: char| {
            c.is_whitespace() || ".;!?\u{3002}*-+\u{2022}".contains(c)
        });
        let next = CONNECTORS
            .iter()
            .find_map(|word| whole(rest, word))
            .unwrap_or(rest)
            .trim_start();
        if opens(next, 0).is_none() && whole(rest, "or").is_none() {
            return start..end;
        }
        end = sentence_end(direct, direct.len() - rest.len());
    }
}

/// The quotations and codes in a stretch of text. A clock time, a count, a
/// position and a file name are not codes.
pub(super) fn codes(plain: &str, direct: &str, span: Range<usize>) -> Vec<String> {
    let said = &direct[span.clone()];
    let quotes = quoted(said);
    let mut found: Vec<String> = quotes
        .iter()
        .map(|q| plain[span.start + q.start..span.start + q.end].to_owned())
        .collect();
    let words: Vec<&str> = plain[span].split_whitespace().collect();
    found.extend(
        (0..words.len())
            .filter(|&i| !counted(&words, i))
            .flat_map(|i| words[i].split([',', ';', '(', ')', '"', '\u{3002}']))
            .map(|word| word.trim_matches(|c: char| !c.is_alphanumeric()))
            .filter(|word| word.contains(|c: char| c.is_ascii_digit()) && !word.contains(':'))
            .filter(|word| !claims::work(word))
            .map(str::to_owned),
    );
    found
}

/// Whether a number counts things, as in "3 digits", or gives a position, as in
/// "line 3" or "the 3rd".
fn counted(words: &[&str], i: usize) -> bool {
    let number = words[i].trim_end_matches([',', '.', ';', '!', '?', ')']);
    let ordinal = ["st", "nd", "rd", "th"]
        .iter()
        .find_map(|end| number.strip_suffix(end));
    if ordinal.is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) {
        return true;
    }
    if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let position = i > 0
        && matches!(
            words[i - 1].to_ascii_lowercase().as_str(),
            "line"
                | "lines"
                | "page"
                | "step"
                | "column"
                | "row"
                | "section"
                | "chapter"
                | "version"
        );
    // "412 is upstairs" does not count anything.
    let things = number == words[i]
        && number.len() < 4
        && words.get(i + 1).is_some_and(|next| {
            let next = next.trim_end_matches(|c: char| !c.is_alphanumeric());
            next.len() > 3
                && next.ends_with('s')
                && next.bytes().all(|b| b.is_ascii_lowercase())
                && !matches!(
                    next,
                    "this" | "always" | "perhaps" | "upstairs" | "downstairs"
                )
        });
    position || things
}

/// A second code that the withheld values do not cover. A clock time is not one.
pub(super) fn leftover(text: &str, values: &[String]) -> bool {
    let mut text = text.to_owned();
    for value in values {
        text = text.replace(value.as_str(), " ");
    }
    text.split(|c: char| c.is_whitespace() || ",;()\"".contains(c))
        .any(|word| word.contains(|c: char| c.is_ascii_digit()) && !word.contains(':'))
}

/// Where "and I ..." starts another statement.
pub(super) fn clause(lower: &str) -> Option<usize> {
    [
        " and i ",
        " and i'm ",
        " and my ",
        " and we ",
        " and he ",
        " and she ",
    ]
    .iter()
    .filter_map(|p| lower.find(p))
    .min()
}

/// Whether "my wife is Anna" states a value. "My wife is leaving me" does not.
pub(super) fn plausible(plain: &str, direct: &str, start: usize) -> bool {
    let said = &plain[start..sentence_end(direct, start)];
    let said = said.split(',').next().unwrap_or(said);
    said.contains(|c: char| c == '"' || !c.is_ascii() || c.is_ascii_digit())
        || said
            .split_whitespace()
            .any(|w| w.starts_with(|c: char| c.is_ascii_uppercase()) && w != "I")
}

/// An activity can describe a person. For other details the activity
/// can itself be the value, as in "My hobby is working with wood."
fn person(noun: &str) -> bool {
    [
        "wife", "husband", "partner", "spouse", "mother", "father", "parent", "mom", "dad",
        "sister", "brother", "child", "son", "daughter", "friend",
    ]
    .contains(&noun)
}

fn happening(direct: &str, start: usize) -> bool {
    let said = &direct[start..sentence_end(direct, start)];
    let first = said
        .split(|c: char| !c.is_alphanumeric() && c != '\'')
        .next()
        .unwrap_or_default();
    (first.ends_with("ing") && said.trim_end().contains(' '))
        || matches!(
            first,
            "at" | "in" | "on" | "with" | "from" | "here" | "there" | "away" | "very" | "so"
        )
        || discussed(said)
}

/// Whether the person names the detail as their own, as in "my code".
pub(super) fn owned(lower: &str, at: usize) -> bool {
    ["my", "our", "\u{b0b4}", "\u{c81c}", "\u{c6b0}\u{b9ac}"]
        .iter()
        .any(|owner| {
            lower[..at]
                .trim_end()
                .strip_suffix(owner)
                .is_some_and(|rest| !rest.ends_with(char::is_alphanumeric))
        })
}

/// "What is my password?" and "This is my password" put no value before the name.
pub(super) fn pointer(before: &str) -> bool {
    let words: Vec<&str> = before.split_whitespace().collect();
    let asks = |word: Option<&&str>| {
        word.is_some_and(|w| {
            matches!(
                *w,
                "what" | "where" | "which" | "how" | "who" | "when" | "why"
            )
        })
    };
    asks(words.first())
        || asks(words.last())
        || matches!(words[..], ["this" | "that" | "it" | "here" | "there"])
}

/// A one-word name such as "code" is also an ordinary word. "My code is slow"
/// and "my email is full of spam" do not state a value.
pub(super) fn remark(
    plain: &str,
    direct: &str,
    start: usize,
    label: &str,
    (joins, the): (bool, bool),
) -> bool {
    let end = sentence_end(direct, start);
    let sentence = &direct[start..end];
    let head = sentence
        .split_once(", ")
        .map_or(sentence, |(before, _)| before);
    // Without "is", only "my code 4417" states a value, not "my code has 3 bugs".
    let head = match head.split_whitespace().next() {
        Some(first) if !joins => first,
        _ => head,
    };
    let code = head.contains(|c: char| c.is_ascii_digit() || c == '@' || c == '_');
    let typed = &plain[start..start + head.len()];
    let upper = typed.contains(char::is_uppercase);
    // "ALPHA BRAVO" can be a code. "really messy" describes one.
    let capitals = upper && !typed.contains(char::is_lowercase);
    let more = head
        .trim_end_matches(['.', '!', '?', ';', ' ', '\n'])
        .contains(' ');
    let first = head
        .split(|c: char| !c.is_alphanumeric())
        .next()
        .unwrap_or_default();
    match label {
        "code" | "number" | "pin" | "phone" | "email" | "badge" => {
            // A digit can make an apparent activity a value. Code about a
            // particular line or error is recognized separately as work.
            (joins && !code && (discussed(head) || happening(direct, start)))
                || (joins && first.len() > 4 && first.ends_with("ed") && first == head.trim_end())
                || (label == "code" && claims::work(head))
                || (!code && !capitals && (!joins || more || (the && !upper)))
        }
        "account" | "address" if !joins => !code,
        // Any words can be a name, an address or a password. "Running wolf"
        // reads like an activity, so only a known remark is left alone.
        "address" | "account" | "name" | "password" | "passcode" | "secret" | "login"
        | "username" => {
            joins
                && !typed.starts_with(char::is_uppercase)
                && (discussed(description_clause(direct, start, end))
                    || (label == "name" && document_position(sentence)))
        }
        _ => false,
    }
}

/// A comma can introduce another value. Only separate a clear question
/// or task with no code or quotation of its own.
fn description_clause(direct: &str, start: usize, end: usize) -> &str {
    let sentence = &direct[start..end];
    if let Some((before, after)) = sentence.split_once(", ")
        && after
            .chars()
            .all(|c| c.is_ascii_alphabetic() || matches!(c, ' ' | '\''))
        && (super::task(after) || direct[end..].starts_with('?'))
    {
        return before;
    }
    sentence
}

/// Only a complete processing state is a remark. "Encrypted wolf" can be a password.
fn processed(state: &str) -> bool {
    matches!(
        state,
        "hashed"
            | "salted"
            | "encrypted"
            | "encoded"
            | "stored"
            | "saved"
            | "logged"
            | "shared"
            | "used"
            | "reused"
            | "masked"
            | "validated"
            | "checked"
            | "generated"
            | "rejected"
            | "accepted"
            | "changed"
            | "needed"
            | "blocked"
            | "locked"
            | "disabled"
            | "suspended"
            | "compromised"
            | "leaked"
            | "exposed"
            | "hardcoded"
    )
}

fn document_position(text: &str) -> bool {
    ["on line ", "on page "].iter().any(|prefix| {
        text.trim_end()
            .strip_prefix(prefix)
            .is_some_and(|number| !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()))
    })
}

/// Recognize a complete description. A preposition, negation or processing
/// verb alone cannot tell a remark from a passphrase such as "on the moon".
fn discussed(sentence: &str) -> bool {
    let description = sentence.trim_end();
    let description = description
        .strip_prefix("not ")
        .or_else(|| description.strip_prefix("no longer "))
        .unwrap_or(description);
    let state = [" again", " now", " today", " twice"]
        .iter()
        .find_map(|suffix| description.strip_suffix(suffix))
        .unwrap_or(description);
    if let Some(file) = state.strip_prefix("hardcoded in ") {
        return file.contains('.')
            && file.chars().all(|c| c.is_ascii_alphabetic() || c == '.')
            && claims::work(file);
    }
    processed(state)
        || [
            "wrong",
            "lost",
            "missing",
            "broken",
            "slow",
            "invalid",
            "incorrect",
            "expired",
            "misspelled",
            "misleading",
            "nullable",
            "unique",
            "spelled wrong",
            "too short",
            "too long",
            "too weak",
            "full",
            "ugly",
            "messy",
            "ready",
            "failing",
            "working",
            "outdated",
            "public",
            "private",
            "correct",
            "fine",
            "done",
            "optional",
            "required",
            "mandatory",
            "empty",
            "null",
            "legacy",
            "redundant",
            "duplicated",
            "the same",
            "the same as before",
            "what i told you",
            "too short for the form",
            "too long for the form",
            "spelled wrong in the readme",
            "full of spam",
            "stored in plain text",
            "stored in plaintext",
            "validated on the server",
            "checked on the server",
            "hashed with bcrypt",
            "hashed with sha256",
        ]
        .contains(&state)
}

/// Whether a statement describes the detail, as in "The password is validated in
/// auth.rs and the token has 3 parts", and gives no value. `owned` marks
/// "my password", where more of the words can be the value.
pub(super) fn described(plain: &str, direct: &str, start: usize, kind: &Kind, owned: bool) -> bool {
    let end = sentence_end(direct, start);
    let sentence = &direct[start..end];
    if !codes(plain, direct, start..end).is_empty() {
        return false;
    }
    let cut = [", ", " and ", " but ", " (", " \u{2014} "]
        .iter()
        .filter_map(|mark| sentence.find(mark))
        .min()
        .unwrap_or(sentence.len());
    let (clause, rest) = sentence.split_at(cut);
    let clause = clause.trim_end_matches(['.', '!', '?', ';', ',', ' ', '\n']);
    // "password: String,"
    if matches!(
        clause,
        "string" | "&str" | "str" | "bool" | "text" | "varchar" | "int"
    ) {
        return true;
    }
    if [" it's ", " it is ", " is "]
        .iter()
        .any(|verb| rest.contains(verb))
    {
        return false;
    }
    let noun = kind.name().rsplit(' ').next().unwrap_or_default();
    if !matches!(kind, Kind::Named(_)) || matches!(noun, "port" | "number" | "phone" | "email") {
        // Such a value has a digit or an at sign, unless it is spelled out.
        return !sentence.contains('@') && !spelled(sentence);
    }
    if plain[start..].starts_with(char::is_uppercase) {
        return false;
    }
    let mut words = clause.split(' ');
    let first = words.next().unwrap_or_default();
    let next = words.next().unwrap_or_default();
    let state = discussed(first)
        || matches!(
            first,
            "read"
                | "loaded"
                | "parsed"
                | "compared"
                | "handled"
                | "displayed"
                | "shown"
                | "printed"
                | "rendered"
                | "formatted"
                | "passed"
                | "sent"
                | "truncated"
        );
    let placed = matches!(
        next,
        "in" | "on"
            | "by"
            | "with"
            | "from"
            | "before"
            | "after"
            | "at"
            | "to"
            | "as"
            | "for"
            | "when"
            | "if"
            | "against"
            | "twice"
    );
    discussed(clause)
        || (state && first != "changed" && placed && (!owned || claims::work(clause)))
        || (!owned
            && !next.is_empty()
            && matches!(
                first,
                "a" | "an" | "already" | "always" | "never" | "not" | "too"
            ))
}

/// "Four four one seven" is a number too.
fn spelled(sentence: &str) -> bool {
    let digit = |word: &&str| {
        matches!(
            *word,
            "zero"
                | "one"
                | "two"
                | "three"
                | "four"
                | "five"
                | "six"
                | "seven"
                | "eight"
                | "nine"
                | "ten"
                | "eleven"
                | "twelve"
                | "twenty"
                | "hundred"
        )
    };
    sentence
        .split(|c: char| !c.is_alphabetic())
        .filter(digit)
        .count()
        > 0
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
) -> Result<Option<String>, Unclear> {
    let (joins, start) = separator(lower, after);
    if lower[start..].starts_with("[not kept: ") || lower[after..].starts_with(']') {
        return Ok(None);
    }
    if joins && let Some(span) = opens(direct, start) {
        return Ok(Some(quoted_value(plain, direct, span)?.to_owned()));
    }
    let end = sentence_end(direct, start);
    let sentence = &direct[start..end];
    // An unquoted prefix followed by a quoted value is ambiguous too.
    if !quoted(sentence).is_empty() {
        return Err(Unclear);
    }
    let word = token(&plain[..end], start);
    let digits = word.contains(|c: char| c.is_ascii_digit());
    if !matches!(kind, Kind::Named(_)) || !joins {
        if digits {
            // "The room number is 3 digits long."
            let words: Vec<&str> = plain[start..end].split_whitespace().collect();
            if !asked && counted(&words, 0) {
                return Ok(None);
            }
            // Do not keep part of a code that has more than one group.
            if continues(&lower[start + word.len()..]) {
                return Err(Unclear);
            }
            return Ok(Some(word.to_owned()));
        }
        let stated = joins && lower[after..].starts_with(|c: char| !hangul(c));
        return if stated && !matches!(kind, Kind::Named(_)) {
            Err(Unclear)
        } else {
            Ok(None)
        };
    }
    // The rule stays in force while people talk about the detail itself.
    let noun = kind.name().rsplit(' ').next().unwrap_or_default();
    if korean_command(sentence)
        || (!asked
            && (identifier(noun) || noun == "name")
            && !plain[start..].starts_with(char::is_uppercase)
            && discussed(description_clause(direct, start, end)))
        || (!asked && person(noun) && happening(direct, start) && !plausible(plain, direct, start))
    {
        return Ok(None);
    }
    let cut = sentence
        .char_indices()
        .find(|&(at, c)| {
            (mark(c) && instructs(connected(&sentence[at..])))
                && (c != '-' || sentence[..at].ends_with(' '))
        })
        .map_or(sentence.len(), |(at, _)| at);
    let mut value = plain[start..start + cut].trim_end_matches([' ', ',']);
    for ending in KOREAN_ENDINGS {
        if let Some(stem) = value.strip_suffix(ending)
            && !stem.is_empty()
        {
            value = stem;
            break;
        }
    }
    if !asked && let Some(at) = clause(&value.to_ascii_lowercase()) {
        value = value[..at].trim_end();
    }
    if value.is_empty() {
        return if asked { Err(Unclear) } else { Ok(None) };
    }
    let lower = value.to_ascii_lowercase();
    let mixed = [" and ", " but ", " (", " \u{2014} "];
    if value.contains([',', '"', '\n']) || mixed.iter().any(|m| lower.contains(m)) {
        // One code before other words is certain. A phrase or address is not.
        let rest = &lower[word.len()..];
        let certain = digits
            && identifier(noun)
            && !matches!(noun, "address" | "\u{c8fc}\u{c18c}")
            && (rest.starts_with(',') || mixed.iter().any(|m| rest.starts_with(m)))
            && !continues(rest);
        return if certain {
            Ok(Some(word.to_owned()))
        } else {
            Err(Unclear)
        };
    }
    let last = lower.rsplit(' ').next().unwrap_or_default();
    if direct[start + value.len()..].starts_with('.')
        && !direct[start + value.len() + 1..].trim().is_empty()
        && (matches!(last, "dr" | "mr" | "mrs" | "ms" | "st" | "prof")
            || last.len() == 1 && lower != last)
    {
        return Err(Unclear);
    }
    Ok(Some(value.to_owned()))
}
