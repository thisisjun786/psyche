// SPDX-License-Identifier: MIT
//! Local clues for the link and time paths. Neither is a restriction on other paths.
mod calendar;
mod time;

use super::super::claim::{Moment, Span};
use std::collections::HashSet;

pub(super) use calendar::occurrence;
pub(super) const HAPPENED: &str = "happened";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Hints {
    pub names: Vec<String>,
    pub time: Option<Span>,
}

/// The host can always specify or clear this selection in Scope.
pub(super) fn edition(question: &str) -> Option<super::super::ports::Edition> {
    use super::super::ports::Edition;
    let q = question.to_lowercase();
    let words = q
        .split(|c: char| !c.is_alphabetic())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>();
    let approved = q.contains("납품 승인본")
        || q.contains("납품승인본")
        || words.windows(2).any(|w| w == ["approved", "version"])
        || words
            .windows(3)
            .any(|w| w == ["approved", "for", "delivery"]);
    let latest = q.contains("최신 수정본")
        || q.contains("최신수정본")
        || words.windows(2).any(|w| w == ["latest", "revision"]);
    match (approved, latest) {
        (true, false) => Some(Edition::Approved),
        (false, true) => Some(Edition::Latest),
        _ => None,
    }
}

fn separator(c: char) -> bool {
    !(c.is_alphanumeric() || matches!(c, '\'' | '’' | '-' | '\u{0300}'..='\u{036f}'))
}

fn candidate(word: &str, lower: &str) -> bool {
    let Some(first) = word.chars().next() else {
        return false;
    };
    if !first.is_alphabetic() || first.is_lowercase() {
        return false;
    }
    !matches!(
        lower,
        "i" | "we"
            | "you"
            | "he"
            | "she"
            | "it"
            | "they"
            | "my"
            | "our"
            | "your"
            | "a"
            | "an"
            | "the"
            | "and"
            | "or"
            | "in"
            | "on"
            | "at"
            | "to"
            | "from"
            | "what"
            | "what's"
            | "who"
            | "who's"
            | "whom"
            | "whose"
            | "where"
            | "when"
            | "which"
            | "why"
            | "how"
            | "did"
            | "do"
            | "does"
            | "was"
            | "were"
            | "is"
            | "are"
            | "has"
            | "have"
            | "had"
            | "can"
            | "could"
            | "would"
            | "should"
            | "will"
            | "tell"
            | "show"
            | "find"
            | "please"
            | "remember"
            | "remind"
            | "before"
            | "after"
            | "since"
            | HAPPENED
            | "during"
            | "until"
            | "by"
            | "last"
            | "next"
            | "this"
            | "today"
            | "tomorrow"
            | "yesterday"
            | "monday"
            | "tuesday"
            | "wednesday"
            | "thursday"
            | "friday"
            | "saturday"
            | "sunday"
    )
}

/// Extract distinct name candidates in source order and at most one UTC interval.
/// Without an explicit year, calendar dates refer to the year of `now`.
#[must_use]
pub fn hints(question: &str, now: Moment) -> Hints {
    local_hints(question, now, None)
}

pub(super) fn local_hints(question: &str, now: Moment, offset: Option<i32>) -> Hints {
    let question = question.trim();
    let words: Vec<_> = question
        .split(separator)
        .map(|w| w.trim_matches(['\'', '’', '-']))
        .filter(|w| !w.is_empty())
        .collect();
    let lower: Vec<_> = words.iter().map(|w| w.to_lowercase()).collect();
    let tokens: Vec<_> = lower.iter().map(String::as_str).collect();
    let time = time::parse(&tokens, &calendar::Date::at(now.local(offset)))
        .and_then(|span| span.into_utc(offset));
    let mut names = Vec::new();
    let mut seen = HashSet::new();
    for (i, (&word, &token)) in words.iter().zip(&tokens).enumerate() {
        let name = word
            .strip_suffix("'s")
            .or_else(|| word.strip_suffix("’s"))
            .unwrap_or(word);
        if time::month(token).is_some() && (token != "may" || time.is_some() || i == 0) {
            continue;
        }
        if candidate(name, token) && seen.insert(name.to_lowercase()) {
            names.push(name.to_owned());
        }
    }
    for token in question.split_whitespace() {
        let path = token.trim_matches(|c: char| !c.is_alphanumeric() && c != '/');
        if path
            .rsplit_once('.')
            .is_some_and(|(stem, ext)| !stem.is_empty() && ext.chars().any(char::is_alphabetic))
            && seen.insert(path.to_lowercase())
        {
            names.push(path.to_owned());
        }
    }
    Hints { names, time }
}

pub(super) fn timestamp(moment: Moment, offset: Option<i32>) -> String {
    calendar::render(moment.local(offset), offset)
}

#[cfg(test)]
mod tests;
