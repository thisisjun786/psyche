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

// Keep quoted examples opaque to the command parser, including punctuation
// that would otherwise begin another command. Still filter their values.
fn unquoted(text: &str) -> String {
    let mut closing = None;
    let mut out = String::new();
    for (at, c) in text.char_indices() {
        let apostrophe = c == '\''
            && text[..at].ends_with(char::is_alphanumeric)
            && text[at + 1..].starts_with(char::is_alphanumeric);
        if let Some(end) = closing {
            if c == end && !apostrophe {
                closing = None;
            }
            continue;
        }
        closing = match c {
            '"' | '\x60' => Some(c),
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

fn instruction(text: &str) -> Result<bool, &'static str> {
    let mut requested = false;
    let personal = !mentions(text).is_empty()
        || text.contains(|c: char| c.is_ascii_digit())
        || [
            "my ",
            "\u{bc88}\u{d638}",
            "\u{be44}\u{bc00}",
            "\u{c8fc}\u{c18c}",
        ]
        .iter()
        .any(|word| text.contains(word));
    for sentence in text.split(['.', '!', '?', ';', '\n']) {
        let sentence = sentence.trim();
        if sentence.starts_with('>') {
            continue;
        }
        for verb in [
            "\u{ae30}\u{c5b5}\u{d558}\u{c9c0} \u{b9c8}",
            "\u{c800}\u{c7a5}\u{d558}\u{c9c0} \u{b9c8}",
            "\u{ae30}\u{c5b5}\u{d558}\u{c9c0}\u{b9c8}",
            "\u{c800}\u{c7a5}\u{d558}\u{c9c0}\u{b9c8}",
        ] {
            if let Some((subject, ending)) = sentence.rsplit_once(verb)
                && personal
                && (subject.trim().is_empty()
                    || !mentions(subject).is_empty()
                    || subject.contains(|c: char| c.is_ascii_digit())
                    || ["\u{bc88}\u{d638}", "\u{be44}\u{bc00}", "\u{c8fc}\u{c18c}"]
                        .iter()
                        .any(|word| subject.contains(word)))
                && matches!(ending, "" | "\u{c694}" | " \u{c918}" | "\u{c138}\u{c694}")
            {
                requested = true;
            }
        }
        // A direct imperative can also follow a value or "use it but".
        let clause = match sentence.rsplit_once(" but ") {
            Some((before, after))
                if before.starts_with("use ")
                    || before.ends_with("use it")
                    || before.contains(|c: char| c.is_ascii_digit()) =>
            {
                after
            }
            _ => sentence,
        };
        let clause = match clause.rsplit_once(',') {
            Some((before, after))
                if before.trim_end().ends_with(|c: char| c.is_ascii_digit())
                    || (before.starts_with("my ") && before.contains(" is "))
                    || (before.contains(|c: char| c.is_ascii_digit())
                        && LABELS.iter().any(|(label, _)| before.ends_with(label)))
                    || before == "please"
                    || before.ends_with("use it") =>
            {
                after.trim()
            }
            _ => clause,
        };
        let clause = clause.strip_prefix("please ").unwrap_or(clause);
        let Some(object) = ["don't ", "do not "]
            .into_iter()
            .find_map(|p| clause.strip_prefix(p))
            .and_then(|s| {
                ["keep ", "remember ", "save "]
                    .into_iter()
                    .find_map(|v| s.strip_prefix(v))
            })
        else {
            continue;
        };
        let detail = object
            .strip_prefix("my ")
            .or_else(|| object.strip_prefix("the "))
            .unwrap_or(object);
        let detail = detail.strip_prefix("hotel ").unwrap_or(detail);
        if mentions(detail).iter().any(|&(at, _, _)| at == 0)
            || (personal
                && (object.starts_with("it ")
                    || matches!(object.split(',').next(), Some("it" | "this" | "that"))))
        {
            requested = true;
        } else if (object.starts_with("my ")
            && !matches!(
                detail.split_whitespace().next(),
                Some("file" | "output" | "receipt" | "work" | "changes")
            ))
            || detail.split_whitespace().take(2).any(|w| {
                matches!(
                    w,
                    "badge" | "number" | "code" | "address" | "password" | "pin"
                )
            })
        {
            return Err(ASK);
        }
    }
    Ok(requested)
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
    if let Some((_, kind)) = LABELS
        .iter()
        .find(|(label, kind)| rules.contains(kind) && release(&lower, label))
    {
        rules.remove(kind);
        return Ok(Turn {
            stored: text,
            values: Vec::new(),
        });
    }
    let direct = unquoted(&lower);
    if instruction(&direct)? {
        let kinds: Kinds = mentions(&direct).iter().map(|&(_, kind, _)| kind).collect();
        // A pronoun after another personal identifier cannot authorize
        // keeping that identifier under an unrelated supported label.
        let other = direct.match_indices("my ").any(|(at, _)| {
            let noun = direct[at + 3..]
                .strip_prefix("hotel ")
                .unwrap_or(&direct[at + 3..]);
            let mut words = noun.split_whitespace();
            let first = words.next();
            matches!(first, Some("pin" | "password" | "address"))
                || (matches!(words.next(), Some("number" | "code"))
                    && !LABELS.iter().any(|(label, _)| noun.starts_with(label)))
        });
        if kinds.len() != 1 || other {
            return Err(ASK);
        }
        rules.extend(kinds);
    }
    filter(text, rules)
}

fn mentions(lower: &str) -> Vec<(usize, Kind, &'static str)> {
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
            mentions.push((at, kind, label));
        }
    }
    mentions
}

pub(super) fn filter(text: String, rules: &Kinds) -> Result<Turn, &'static str> {
    let lower = text.to_ascii_lowercase().replace('\u{2019}', "'");
    let mut named = false;
    let mut found = std::collections::BTreeMap::new();
    for (at, kind, label) in mentions(&lower) {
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
    if found.is_empty() {
        // The CLI joins typed words and documents with a newline. Digits
        // on an unrelated line do not make a label ambiguous.
        if named
            && lower.lines().any(|line| {
                line.contains(|c: char| c.is_ascii_digit())
                    && mentions(line)
                        .iter()
                        .any(|(_, kind, _)| rules.contains(kind))
            })
        {
            return Err(ASK);
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_commands_and_reported_requests_are_chat() {
        for command in [
            "Do not save the output to disk; show it here instead",
            "Don't keep retrying",
            "Please don't keep the receipt",
            "Do not save the file",
            "Do not save this file",
            "Don't keep my output",
            "\u{d30c}\u{c77c}\u{c744} \u{c800}\u{c7a5}\u{d558}\u{c9c0} \u{b9c8}",
            "Do not save the file with the room number",
            "She said, \"Don't keep my room number.\"",
            "In 2025 he said, don't save my room number.",
            "He said, don't save my room number.",
            "'Do not remember my room number.'",
            "They said do not save my room number.",
            "\u{201c}My room number is 123. Don\u{2019}t keep it.\u{201d}",
            "I don't keep my room number.",
            "\u{bc29} \u{bc88}\u{d638}\u{b294} \u{ae30}\u{c5b5}\u{d558}\u{c9c0} \u{b9c8}\u{b77c}\u{ace0} \u{d588}\u{b2e4}.",
        ] {
            for text in [command.to_owned(), format!("Room number 123. {command}")] {
                let mut rules = Kinds::new();
                let turn = prepare(text.clone(), &mut rules).unwrap();
                assert_eq!(turn.stored, text);
                assert!(rules.is_empty(), "{text}");
            }
        }
    }

    #[test]
    fn unsupported_details_are_never_bound_to_an_unrelated_label() {
        for text in [
            "My badge number is A12B, don't keep it.",
            "My badge number is 0123, don't keep it.",
            "Room number 123. Do not save my badge number.",
            "Room number 123. My badge number is 0123. Don't keep it.",
            "Room number 123. My account number is 0123. Don't keep it.",
            "Don't remember my phone number.",
        ] {
            let mut rules = Kinds::new();
            assert!(prepare(text.into(), &mut rules).is_err(), "{text}");
            assert!(rules.is_empty());
        }
    }

    #[test]
    fn data_only_filters_existing_rules() {
        let rules = Kinds::from([Kind::Room]);
        let text = "Don't keep my locker number. Locker number 321. Room number 123.";
        let turn = filter(text.into(), &rules).unwrap();
        assert_eq!(turn.values, ["123"]);
        assert!(turn.stored.contains("321"));
        assert!(filter("My badge number is 321, don't keep it.".into(), &rules).is_ok());
    }
}
