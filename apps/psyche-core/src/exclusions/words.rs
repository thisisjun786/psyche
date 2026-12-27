// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Deliberately bounded grammar. Only a whole, affirmative release changes
//! the rule back. Never infer an exclusion value from nearby dates or times.
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Kind {
    Room,
    Locker,
    Door,
}

pub(super) type Kinds = BTreeSet<Kind>;

const LABELS: &[(&str, Kind)] = &[
    ("room number", Kind::Room),
    ("locker number", Kind::Locker),
    ("door code", Kind::Door),
    ("room", Kind::Room),
    ("locker", Kind::Locker),
    (
        "\u{b3c4}\u{c5b4}\u{b77d} \u{be44}\u{bc00}\u{bc88}\u{d638}",
        Kind::Door,
    ),
    ("\u{bb38} \u{cf54}\u{b4dc}", Kind::Door),
    ("\u{bb38} \u{c554}\u{d638}", Kind::Door),
    ("\u{bc29}\u{bc88}\u{d638}", Kind::Room),
    ("\u{ac1d}\u{c2e4}\u{bc88}\u{d638}", Kind::Room),
    ("\u{c0ac}\u{bb3c}\u{d568}\u{bc88}\u{d638}", Kind::Locker),
    ("\u{bc29} \u{bc88}\u{d638}", Kind::Room),
    ("\u{ac1d}\u{c2e4} \u{bc88}\u{d638}", Kind::Room),
    ("\u{c0ac}\u{bb3c}\u{d568} \u{bc88}\u{d638}", Kind::Locker),
    ("\u{bb38} \u{be44}\u{bc00}\u{bc88}\u{d638}", Kind::Door),
    ("\u{b3c4}\u{c5b4} \u{cf54}\u{b4dc}", Kind::Door),
    ("\u{cd9c}\u{c785}\u{bb38} \u{cf54}\u{b4dc}", Kind::Door),
    (
        "\u{d604}\u{ad00} \u{be44}\u{bc00}\u{bc88}\u{d638}",
        Kind::Door,
    ),
];

const ASK: &str = "Nothing sent. Please name one room number, locker number or door code and give its digits directly after the label.";

fn release(text: &str, label: &str) -> bool {
    let text = text.trim().trim_end_matches(['.', '!']);
    [
        format!("you can keep my {label} now"),
        format!("you may keep my {label} now"),
        format!("you can remember my {label} now"),
        format!("you can keep my {label}"),
        format!("you may now keep my {label}"),
        format!("you can now keep my {label}"),
        format!("you may remember my {label} now"),
        format!(
            "\u{c774}\u{c81c} \u{b0b4} {label}\u{b97c} \u{ae30}\u{c5b5}\u{d574}\u{b3c4} \u{b3fc}"
        ),
        format!("\u{c774}\u{c81c} {label}\u{b294} \u{ae30}\u{c5b5}\u{d574}\u{b3c4} \u{b3fc}"),
        format!(
            "\u{c774}\u{c81c} \u{b0b4} {label}\u{b294} \u{ae30}\u{c5b5}\u{d574}\u{b3c4} \u{b3fc}"
        ),
        format!("\u{c774}\u{c81c} {label}\u{b97c} \u{ae30}\u{c5b5}\u{d574}\u{b3c4} \u{b3fc}"),
    ]
    .iter()
    .any(|phrase| phrase == text)
}

fn instruction(text: &str) -> bool {
    [
        "don't keep",
        "do not keep",
        "don't remember",
        "do not remember",
        "don't save",
        "do not save",
        "\u{ae30}\u{c5b5}\u{d558}\u{c9c0} \u{b9c8}",
        "\u{c800}\u{c7a5}\u{d558}\u{c9c0} \u{b9c8}",
        "\u{ae30}\u{c5b5}\u{d558}\u{c9c0}\u{b9c8}",
        "\u{c800}\u{c7a5}\u{d558}\u{c9c0}\u{b9c8}",
    ]
    .iter()
    .any(|phrase| {
        text.match_indices(phrase).any(|(at, _)| {
            !matches!(
                text[..at].split_whitespace().next_back(),
                Some("i" | "we" | "they")
            )
        })
    })
}

fn number(after: &str) -> Result<Option<&str>, &'static str> {
    let tail = after.trim_start();
    let tail = tail
        .strip_prefix(['\u{b294}', '\u{c740}', '\u{ac00}', '\u{c774}'])
        .unwrap_or(tail)
        .trim_start();
    let prefix = [
        "is now ",
        "is still ",
        "is ",
        "was ",
        ":",
        "=",
        "#",
        "'s ",
        "has changed to ",
    ]
    .into_iter()
    .find_map(|p| tail.strip_prefix(p));
    let value = prefix.unwrap_or(tail).trim_start();
    let end = value.bytes().take_while(u8::is_ascii_digit).count();
    if end == 0 {
        return if prefix.is_some() { Err(ASK) } else { Ok(None) };
    }
    // Do not keep a partial code if the value is more than one digit group.
    let rest = &value[end..];
    if rest.starts_with(['-', '/', ':'])
        || rest.starts_with(|c: char| c.is_ascii_alphanumeric())
        || rest.trim_start().starts_with(|c: char| c.is_ascii_digit())
    {
        return Err(ASK);
    }
    Ok(Some(&value[..end]))
}

pub(super) struct Turn {
    pub stored: String,
    pub values: Vec<String>,
}

pub(super) fn prepare(text: String, rules: &mut Kinds) -> Result<Turn, &'static str> {
    let lower = text.to_ascii_lowercase().replace('\u{2019}', "'");
    let mut mentions = Vec::new();
    for &(label, kind) in LABELS {
        for (at, _) in lower.match_indices(label) {
            if lower[..at].ends_with(|c: char| c.is_ascii_alphabetic()) {
                continue;
            }
            if matches!(label, "room" | "locker") {
                // A short label needs a numeric complement. A discussion
                // about a room or locker alone is not an identifier.
                let after = lower[at + label.len()..].trim_start();
                if !after
                    .trim_start_matches(['#', ':', ' '])
                    .starts_with(|c: char| c.is_ascii_digit())
                {
                    continue;
                }
            }
            if release(&lower, label) {
                rules.remove(&kind);
                return Ok(Turn {
                    stored: text,
                    values: Vec::new(),
                });
            }
            mentions.push((at, kind, label));
        }
    }
    if instruction(&lower) {
        let kinds: Kinds = mentions.iter().map(|&(_, kind, _)| kind).collect();
        if kinds.len() != 1 {
            return Err(ASK);
        }
        rules.extend(kinds);
    }
    let mut named = false;
    let mut found = std::collections::BTreeMap::new();
    for (at, kind, label) in mentions {
        if rules.contains(&kind) {
            named = true;
            let after = &lower[at + label.len()..];
            if let Some(value) = number(after)? {
                found.insert(value, label);
            } else if after
                .split(['.', '!', '?', '\n'])
                .next()
                .unwrap_or_default()
                .contains(|c: char| c.is_ascii_digit())
            {
                return Err(ASK);
            }
        }
    }
    if named && found.is_empty() && lower.contains(|c: char| c.is_ascii_digit()) {
        return Err(ASK);
    }
    if found.is_empty() {
        return Ok(Turn {
            stored: text,
            values: Vec::new(),
        });
    }
    // Replace repeat mentions, without eating a different, longer number
    // containing the same digits. Keep values in placeholder order.
    let mut stored = String::new();
    let mut values = Vec::new();
    let mut rest = text.as_str();
    while let Some(at) = rest.find(|c: char| c.is_ascii_digit()) {
        stored.push_str(&rest[..at]);
        rest = &rest[at..];
        let n = rest.bytes().take_while(u8::is_ascii_digit).count();
        let (digits, after) = rest.split_at(n);
        if let Some(label) = found.get(digits) {
            stored.push_str(&format!("[not kept: {label}]"));
            values.push(digits.to_owned());
        } else {
            stored.push_str(digits);
        }
        rest = after;
    }
    stored.push_str(rest);
    Ok(Turn { stored, values })
}
