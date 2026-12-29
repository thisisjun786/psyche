// SPDX-License-Identifier: AGPL-3.0-only
mod korean;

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

fn weekday(word: &str) -> Option<i64> {
    Some(match word {
        "monday" => 0,
        "tuesday" => 1,
        "wednesday" => 2,
        "thursday" => 3,
        "friday" => 4,
        "saturday" => 5,
        "sunday" => 6,
        _ => return None,
    })
}

fn unit(word: &str) -> Option<&str> {
    let singular = word.strip_suffix('s').unwrap_or(word);
    matches!(singular, "day" | "week" | "month" | "year").then_some(singular)
}

fn ones(word: &str) -> Option<i32> {
    Some(match word {
        "one" => 1,
        "two" => 2,
        "three" => 3,
        "four" => 4,
        "five" => 5,
        "six" => 6,
        "seven" => 7,
        "eight" => 8,
        "nine" => 9,
        _ => return None,
    })
}

fn tens(word: &str) -> Option<i32> {
    Some(match word {
        "twenty" => 20,
        "thirty" => 30,
        "forty" => 40,
        "fifty" => 50,
        "sixty" => 60,
        "seventy" => 70,
        "eighty" => 80,
        "ninety" => 90,
        _ => return None,
    })
}

fn count(word: &str) -> Option<i32> {
    if let Some((ten, one)) = word.split_once('-') {
        return Some(tens(ten)? + ones(one)?);
    }
    ones(word).or_else(|| tens(word)).or_else(|| {
        Some(match word {
            "a" | "an" => 1,
            "ten" => 10,
            "eleven" => 11,
            "twelve" => 12,
            "thirteen" => 13,
            "fourteen" => 14,
            "fifteen" => 15,
            "sixteen" => 16,
            "seventeen" => 17,
            "eighteen" => 18,
            "nineteen" => 19,
            _ => return word.parse().ok().filter(|n| *n > 0),
        })
    })
}

/// A count, which may be two words as in "twenty five", then its unit.
fn quantity<'a>(words: &[&'a str]) -> Option<(i32, &'a str, usize)> {
    if let [ten, one, u, ..] = words
        && let (Some(ten), Some(one), Some(u)) = (tens(ten), ones(one), unit(u))
    {
        return Some((ten + one, u, 3));
    }
    let [n, u, ..] = words else { return None };
    Some((count(n)?, unit(u)?, 2))
}

/// Whether the words before the count at `i` make it part of a larger, vaguer
/// or fractional amount, as in "two to three weeks ago" or "1.5 weeks ago".
fn blurred(words: &[&str], i: usize) -> bool {
    let number = |w: &str| {
        !matches!(w, "a" | "an") && count(w).is_some()
            || matches!(w, "hundred" | "thousand" | "half")
    };
    let before = &words[..i];
    match before {
        [.., n, u] if count(n).is_some() && unit(u).is_some() => true,
        [.., n, u, "and"] if count(n).is_some() && unit(u).is_some() => true,
        [.., n, "and" | "to"] => number(n),
        [
            ..,
            "than" | "over" | "under" | "nearly" | "almost" | "least" | "most",
        ] => true,
        // "The red one two weeks ago" has a pronoun, not a count.
        [.., n] => *n != "one" && number(n) && numeric(n) == numeric(words[i]),
        [] => false,
    }
}

/// Whether a length of time goes on, as in "two years and three months".
fn continues(rest: &[&str]) -> bool {
    match rest {
        ["and", "a", "half", ..] => true,
        ["and", tail @ ..] => quantity(tail).is_some(),
        _ => quantity(rest).is_some(),
    }
}

/// "It did last two weeks" and "will this last two weeks" have a verb, so a
/// counted window needs words before it that introduce a noun.
fn introduced(before: &[&str], word: &str) -> bool {
    let preposition = |w: &str| {
        matches!(
            w,
            "in" | "over"
                | "during"
                | "within"
                | "for"
                | "from"
                | "since"
                | "before"
                | "after"
                | "until"
                | "through"
        )
    };
    match before {
        [] | [.., "the"] => true,
        [.., p, "this" | "these"] if preposition(p) => true,
        [.., "this" | "these"] => word == "past",
        [.., p] => preposition(p),
    }
}

/// Whether a period is counted back from another event, as in "the last two
/// weeks before the launch". "Last week before lunch" is not.
fn anchored(words: &[&str], i: usize, used: usize) -> bool {
    matches!(
        words.get(i + used),
        Some(&("before" | "after" | "prior" | "preceding" | "leading"))
    ) && (words[i] == "past"
        || quantity(&words[i + 1..]).is_some()
        || i > 0 && words[i - 1] == "the")
}

/// The period that the words name, and the places of all words about time.
pub(super) fn parse(words: &[&str], today: &Date) -> Option<(Span, Vec<usize>)> {
    let mut found = None;
    let mut taken = Vec::new();
    let mut i = 0;
    while i < words.len() {
        let previous = i.checked_sub(1).map_or("", |p| words[p]);
        // "Before the last two weeks" is as open as "before last week".
        let mut before = &words[..i];
        while let [earlier @ .., "the" | "this"] = before {
            before = earlier;
        }
        let lead = before.last().copied().unwrap_or("");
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
        let mut bound = lead;
        let (mut period, used) = match rest {
            _ if korean::written(rest) => match korean::read(words, i, today) {
                korean::Reading::Absent => {
                    i += 1;
                    continue;
                }
                korean::Reading::Unclear => return None,
                korean::Reading::Date(span, used, particle) => {
                    bound = particle;
                    (span, used)
                }
            },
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
            ["last", w, ..] if weekday(w).is_some() => (today.last_weekday(weekday(w)?)?, 2),
            // Without a determiner, "past" can mean "beyond".
            ["past", w, ..] if weekday(w).is_some() && matches!(previous, "the" | "this") => {
                (today.last_weekday(weekday(w)?)?, 2)
            }
            ["past", "day" | "week" | "month" | "year", ..]
                if matches!(previous, "the" | "this") =>
            {
                (today.recent(next, 1)?, 2)
            }
            ["last" | "past", tail @ ..]
                if introduced(&words[..i], word) && quantity(tail).is_some() =>
            {
                let (n, unit, used) = quantity(tail)?;
                if tail.get(used) == Some(&"ago") {
                    return None;
                }
                (today.recent(unit, n)?, used + 1)
            }
            _ if quantity(rest).is_some_and(|(.., used)| rest.get(used) == Some(&"ago")) => {
                let (n, unit, used) = quantity(rest)?;
                if blurred(words, i) {
                    return None;
                }
                (today.relative(unit, -n)?, used + 1)
            }
            [_, _, "ago", ..] => return None,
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
        // "The last two weeks of March" does not end today.
        if matches!(word, "last" | "past" | "previous")
            && (words.get(i + used) == Some(&"of") || anchored(words, i, used))
        {
            // Not the period, but still about time and nothing else.
            taken.extend(i..i + used);
            i += used;
            continue;
        }
        // "The past month and a half" is longer than the part read so far.
        if matches!(word, "last" | "past" | "previous") && continues(&words[i + used..]) {
            return None;
        }
        // "About last week" names a topic, "about two weeks ago" an estimate.
        let topic = previous == "about"
            && matches!(word, "last" | "past" | "previous" | "this" | "yesterday");
        if previous == "about" && !topic
            || matches!(
                lead,
                "around"
                    | "roughly"
                    | "approximately"
                    | "nearly"
                    | "almost"
                    | "between"
                    | "or"
                    | "not"
                    | "except"
                    | "excluding"
            )
            || matches!(before, [.., "other", "than"])
            || matches!(words.get(i + used), Some(&"or" | &"to"))
            || matches!(before, [.., "not" | "or", "before" | "after"])
        {
            return None;
        }
        match bound {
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
        // "Last Saturday, February 24" says one date twice.
        if found.is_some_and(|earlier| earlier != period) {
            return None;
        }
        found = Some(period);
        taken.extend(i..i + used);
        i += used;
    }
    Some((found?, taken))
}
