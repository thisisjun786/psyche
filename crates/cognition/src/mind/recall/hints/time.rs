// SPDX-License-Identifier: MIT
use super::{Span, calendar::Date};

pub(super) fn month(word: &str) -> Option<i64> {
    Some(match word {
        "january" | "jan" => 1,
        "february" | "feb" => 2,
        "march" | "mar" => 3,
        "april" | "apr" => 4,
        "may" => 5,
        "june" | "jun" => 6,
        "july" | "jul" => 7,
        "august" | "aug" => 8,
        "september" | "sept" | "sep" => 9,
        "october" | "oct" => 10,
        "november" | "nov" => 11,
        "december" | "dec" => 12,
        _ => return None,
    })
}

fn digits(word: &str, width: usize) -> Option<i64> {
    if word.len() != width || !word.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    word.parse().ok()
}

fn day(word: &str) -> Option<i64> {
    let number = word.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let value = digits(number, 1).or_else(|| digits(number, 2))?;
    let suffix = match value {
        1 | 21 | 31 => "st",
        2 | 22 => "nd",
        3 | 23 => "rd",
        _ => "th",
    };
    (word == number || word.strip_suffix(suffix) == Some(number)).then_some(value)
}

fn iso(word: &str) -> Option<Span> {
    let mut parts = word.split('-');
    let year = digits(parts.next()?, 4)?;
    let month = digits(parts.next()?, 2)?;
    let day = match parts.next() {
        Some(d) => Some(digits(d, 2)?),
        None => None,
    };
    if parts.next().is_some() {
        return None;
    }
    Date::period(year, Some(month), day)
}

fn numeric(word: &str) -> bool {
    word.starts_with(|c: char| c.is_ascii_digit())
}

// Return the entire expression's width so its year cannot become a second hint.
fn named(words: &[&str], today: &Date) -> Option<(Span, usize)> {
    let (m, d, mut used) = match words {
        [n, "of", m, ..] if numeric(n) => (month(m)?, Some(day(n)?), 3),
        [n, m, ..] if numeric(n) => (month(m)?, Some(day(n)?), 2),
        [m, n, ..] if numeric(n) && digits(n, 4).is_none() => (month(m)?, Some(day(n)?), 2),
        [m, ..] => (month(m)?, None, 1),
        [] => return None,
    };
    if words.get(used) == Some(&"of") && words.get(used + 1).is_some_and(|s| numeric(s)) {
        used += 1;
    }
    let year = match words.get(used) {
        Some(n) if numeric(n) => {
            used += 1;
            digits(n, 4)?
        }
        _ => today.year,
    };
    Some((Date::period(year, Some(m), d)?, used))
}

fn count(word: &str) -> Option<i32> {
    match word {
        "a" | "an" | "one" => Some(1),
        "two" => Some(2),
        "three" => Some(3),
        _ => word.parse::<i32>().ok().filter(|n| *n > 0),
    }
}

pub(super) fn parse(words: &[&str], today: &Date) -> Option<Span> {
    let mut found = None;
    let mut i = 0;
    while i < words.len() {
        let previous = i.checked_sub(1).map_or("", |p| words[p]);
        let rest = &words[i..];
        let word = words[i];
        let next = words.get(i + 1).copied().unwrap_or("");
        let temporal = matches!(
            previous,
            "in" | "on"
                | "during"
                | "before"
                | "after"
                | "since"
                | "until"
                | "by"
                | "through"
                | "from"
                | "of"
                | "year"
        );
        let (mut period, used) = match rest {
            ["day", "before", "yesterday", ..] => (today.relative("day", -2)?, 3),
            ["day", "after", "tomorrow", ..] => (today.relative("day", 2)?, 3),
            ["yesterday", ..] => (today.relative("day", -1)?, 1),
            ["today", ..] => (today.relative("day", 0)?, 1),
            ["tomorrow", ..] => (today.relative("day", 1)?, 1),
            ["last" | "next" | "this", m, ..] if month(m).is_some() => {
                let m = month(m)?;
                let year = match word {
                    "last" if m >= today.month => today.year - 1,
                    "next" if m <= today.month => today.year + 1,
                    _ => today.year,
                };
                (Date::period(year, Some(m), None)?, 2)
            }
            [
                "last" | "this" | "next" | "previous",
                "week" | "month" | "year",
                ..,
            ] => {
                let offset = match word {
                    "this" => 0,
                    "next" => 1,
                    _ => -1,
                };
                (today.relative(next, offset)?, 2)
            }
            [n, unit, "ago", ..] => (today.relative(unit.trim_end_matches('s'), -count(n)?)?, 3),
            _ if numeric(word) && word.contains('-') => (iso(word)?, 1),
            _ if numeric(word)
                && (month(next).is_some()
                    || (next == "of" && rest.get(2).is_some_and(|m| month(m).is_some()))) =>
            {
                named(rest, today)?
            }
            _ if month(word).is_some()
                && (temporal
                    || numeric(next)
                    || found.is_some()
                    || words.len() == 1 && word != "may") =>
            {
                named(rest, today)?
            }
            _ if digits(word, 4).is_some() && (temporal || words.len() == 1 || found.is_some()) => {
                (Date::period(digits(word, 4)?, None, None)?, 1)
            }
            _ => {
                i += 1;
                continue;
            }
        };
        if found.is_some()
            || matches!(
                previous,
                "around" | "about" | "roughly" | "between" | "approximately" | "or" | "not"
            )
            || matches!(words.get(i + used), Some(&"or" | &"to"))
            || (matches!(previous, "before" | "after")
                && i >= 2
                && matches!(words[i - 2], "not" | "or"))
        {
            return None;
        }
        match previous {
            "before" | "until" => {
                period = Span {
                    from: None,
                    to: period.from,
                }
            }
            "after" => {
                period = Span {
                    from: period.to,
                    to: None,
                }
            }
            "since" | "from" => period.to = None,
            "by" | "through" => period.from = None,
            _ => {}
        }
        found = Some(period);
        i += used;
    }
    found
}
