// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Deliberately bounded grammar. A person names a detail in their own words
//! and the core binds the instruction to exactly that value, or asks. Only a
//! whole, affirmative release changes the rule back. Never infer an exclusion
//! value from nearby dates or times.
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

mod phrase;
use phrase::{Declared, declared, opaque, quoted, sentence_end, separator};

/// The stored rule holds only the name of a detail, never its value.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Kind {
    Room,
    Locker,
    Door,
    Named(String),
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

pub(super) const ASK: &str = "Nothing sent. Please state one detail as 'My locker number is 12, don't keep it'. Put a value that contains punctuation or 'and' in double quotes.";

impl Kind {
    /// A longer name that ends in a built-in label uses the built-in rule.
    fn of(label: &str) -> Self {
        LABELS
            .iter()
            .find(|(known, kind)| {
                label == *known
                    || (!matches!(*known, "room" | "locker")
                        && label.ends_with(known)
                        && !matches!(kind, Kind::Named(_)))
            })
            .map_or_else(|| Kind::Named(label.to_owned()), |(_, kind)| kind.clone())
    }

    fn labels(&self) -> Vec<&str> {
        match self {
            Kind::Named(label) => vec![label],
            _ => LABELS
                .iter()
                .filter(|(_, kind)| kind == self)
                .map(|(label, _)| *label)
                .collect(),
        }
    }

    pub(super) fn name(&self) -> &str {
        self.labels()[0]
    }
}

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

fn identifier(word: &str) -> bool {
    matches!(
        word,
        "number"
            | "code"
            | "password"
            | "passcode"
            | "passphrase"
            | "pin"
            | "address"
            | "email"
            | "phone"
            | "birthday"
            | "username"
            | "login"
            | "account"
            | "combination"
            | "secret"
            | "badge"
    ) || [
        "\u{bc88}\u{d638}",
        "\u{be44}\u{bc00}",
        "\u{c554}\u{d638}",
        "\u{c8fc}\u{c18c}",
        "\u{acc4}\u{c88c}",
        "\u{c0dd}\u{c77c}",
    ]
    .iter()
    .any(|noun| word.contains(noun))
}

/// Ordinary work on a project is not a request about a personal detail.
fn work(word: &str) -> bool {
    matches!(
        word,
        "file"
            | "files"
            | "output"
            | "receipt"
            | "work"
            | "changes"
            | "branch"
            | "build"
            | "draft"
            | "test"
            | "tests"
            | "commit"
            | "repo"
            | "project"
            | "function"
            | "script"
            | "app"
            | "server"
    )
}

/// What a direct instruction points at, before any value is read.
#[derive(Default)]
struct Wish {
    /// "it", "this" or "that" stands for a detail stated elsewhere.
    /// It can only mean something stated before this offset.
    pronoun: Option<usize>,
    kinds: Kinds,
    named: Vec<String>,
    /// A clause the person wants left out, as a byte range.
    clause: Option<std::ops::Range<usize>>,
}

fn named(object: &str) -> String {
    object
        .split([',', ':'])
        .next()
        .unwrap_or_default()
        .split_whitespace()
        .take_while(|word| {
            !matches!(
                *word,
                "after"
                    | "for"
                    | "in"
                    | "on"
                    | "once"
                    | "when"
                    | "from"
                    | "anywhere"
                    | "please"
                    | "now"
                    | "around"
                    | "and"
                    | "but"
                    | "or"
                    | "with"
                    | "to"
            )
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn korean(sentence: &str, end: usize, wish: &mut Wish) {
    for stem in [
        "\u{ae30}\u{c5b5}\u{d558}\u{c9c0}",
        "\u{c800}\u{c7a5}\u{d558}\u{c9c0}",
        "\u{ae30}\u{b85d}\u{d558}\u{c9c0}",
        "\u{bcf4}\u{ad00}\u{d558}\u{c9c0}",
        "\u{b0a8}\u{ae30}\u{c9c0}",
    ] {
        for stop in [
            " \u{b9c8}",
            "\u{b9c8}",
            " \u{b9d0}\u{c544}",
            "\u{b9d0}\u{c544}",
        ] {
            let Some((subject, ending)) = sentence.rsplit_once(&format!("{stem}{stop}")) else {
                continue;
            };
            if !matches!(
                ending,
                "" | "\u{c694}"
                    | " \u{c918}"
                    | "\u{c918}"
                    | "\u{c138}\u{c694}"
                    | " \u{c8fc}\u{c138}\u{c694}"
                    | "\u{c8fc}\u{c138}\u{c694}"
            ) {
                continue;
            }
            let subject = subject
                .rsplit([',', '\u{ff0c}'])
                .next()
                .unwrap_or(subject)
                .trim();
            let label = phrase::korean_label(subject);
            if subject.is_empty()
                || subject.contains(|c: char| c.is_ascii_digit())
                || matches!(
                    label,
                    "\u{c774}\u{ac83}"
                        | "\u{c774}\u{ac70}"
                        | "\u{c774}\u{ac74}"
                        | "\u{adf8}\u{ac83}"
                        | "\u{adf8}\u{ac70}"
                        | "\u{adf8}\u{ac74}"
                        | "\u{c774}"
                        | "\u{adf8}"
                )
            {
                wish.pronoun = Some(end);
            } else if let Some((_, kind, _)) = mentions(subject, &Kinds::new()).pop() {
                wish.kinds.insert(kind);
            } else if label.split(' ').count() <= 4 {
                wish.named.push(label.to_owned());
            }
            return;
        }
    }
}

fn instruction(direct: &str, declared: &[Declared]) -> Result<Wish, &'static str> {
    let mut wish = Wish::default();
    let mut start = 0;
    for sentence in direct.split_inclusive(['.', '!', '?', ';', '\n']) {
        let base = start;
        start += sentence.len();
        let sentence = sentence.trim_end_matches(['.', '!', '?', ';', '\n', ' ']);
        if sentence.trim_start().starts_with('>') {
            continue;
        }
        korean(sentence.trim(), start, &mut wish);
        // A direct imperative can also follow a value or "use it but".
        let states = |before: &str| {
            let end = base + before.len();
            before.contains(|c: char| c.is_ascii_digit())
                || declared.iter().any(|d| d.at >= base && d.at < end)
                || before.trim_end().ends_with('"')
        };
        let mut clause = sentence;
        if let Some((before, after)) = clause.rsplit_once(" but ")
            && (before.trim_start().starts_with("use ")
                || before.ends_with("use it")
                || states(before))
        {
            clause = after;
        }
        if let Some((before, after)) = clause.rsplit_once(" and ")
            && (after.starts_with("don't ") || after.starts_with("do not "))
            && (before.contains("use it") || before.contains("use this") || states(before))
        {
            clause = after;
        }
        if let Some((before, after)) = clause.rsplit_once(',')
            && (before.trim_end().ends_with(|c: char| c.is_ascii_digit())
                || (before.trim_start().starts_with("my ") && before.contains(" is "))
                || declared
                    .iter()
                    .any(|d| d.at >= base && d.at < base + before.len())
                || before.trim_end().ends_with('"')
                || (before.contains(|c: char| c.is_ascii_digit())
                    && LABELS.iter().any(|(label, _)| before.ends_with(label)))
                || before.trim() == "please"
                || before.contains("use it")
                || before.contains("use this"))
        {
            clause = after;
        }
        let clause = clause.trim_start();
        let clause = clause.strip_prefix("but ").unwrap_or(clause);
        let clause = clause.strip_prefix("and ").unwrap_or(clause);
        let clause = clause.strip_prefix("please ").unwrap_or(clause);
        let Some(object) = ["don't ", "do not ", "never "]
            .into_iter()
            .find_map(|p| clause.strip_prefix(p))
            .and_then(|s| {
                [
                    "keep ",
                    "remember ",
                    "save ",
                    "store ",
                    "record ",
                    "retain ",
                    "memorize ",
                    "memorise ",
                    "log ",
                    "write down ",
                ]
                .into_iter()
                .find_map(|v| s.strip_prefix(v))
            })
        else {
            continue;
        };
        let object_at = base + (object.as_ptr() as usize - sentence.as_ptr() as usize);
        let mut words = object.split(|c: char| c.is_whitespace() || c == ',');
        let first = words.next().unwrap_or_default();
        let next = words.next().unwrap_or_default();
        let detail = object
            .strip_prefix("my ")
            .or_else(|| object.strip_prefix("our "))
            .or_else(|| object.strip_prefix("the "))
            .unwrap_or(object);
        let detail = detail.strip_prefix("hotel ").unwrap_or(detail);
        if let Some((_, kind, _)) = mentions(detail, &Kinds::new())
            .into_iter()
            .find(|&(at, _, _)| at == 0)
        {
            wish.kinds.insert(kind);
        } else if matches!(first, "it" | "it:" | "this:" | "that:")
            || (matches!(first, "this" | "that")
                && matches!(
                    next,
                    "" | "in" | "after" | "for" | "anywhere" | "on" | "please" | "detail" | "one"
                ))
        {
            wish.pronoun = Some(object_at);
        } else if first == "that"
            && matches!(
                next,
                "i" | "i'm" | "i've" | "i'd" | "my" | "we" | "we're" | "our"
            )
        {
            let from = object_at + "that ".len();
            wish.clause = Some(from..sentence_end(direct, from));
        } else {
            let personal = object.starts_with("my ") || object.starts_with("our ");
            let label = named(detail);
            let last = label.rsplit(' ').next().unwrap_or_default();
            let known = declared.iter().any(|d| related(&label, &d.label));
            if (personal
                && (identifier(last) || !work(label.split(' ').next().unwrap_or_default())))
                || known
                || detail
                    .split_whitespace()
                    .take(2)
                    .any(|w| identifier(w) && w != "email" && w != "account")
            {
                let certain = known
                    || (identifier(last)
                        && (personal
                            || matches!(
                                last,
                                "number"
                                    | "password"
                                    | "passcode"
                                    | "passphrase"
                                    | "pin"
                                    | "address"
                            )));
                if !certain || label.split(' ').count() > 4 {
                    return Err(ASK);
                }
                wish.named.push(label);
            }
        }
    }
    // "Use it once" asks for the same treatment when one detail is stated.
    if declared.len() == 1
        && [
            "use it once",
            "use it only once",
            "use it just once",
            "only use it once",
            "just use it once",
            "use this once",
            "then forget it",
            "and forget it",
        ]
        .iter()
        .any(|phrase| direct.contains(phrase))
    {
        wish.pronoun = Some(direct.len());
    }
    Ok(wish)
}

// "badge" and "badge number" are the same detail. "room number" and
// "badge number" only share a generic noun.
fn related(asked: &str, stated: &str) -> bool {
    asked == stated
        || stated.ends_with(&format!(" {asked}"))
        || asked.split(' ').any(|word| {
            !matches!(
                word,
                "number"
                    | "code"
                    | "password"
                    | "address"
                    | "\u{bc88}\u{d638}"
                    | "\u{be44}\u{bc00}\u{bc88}\u{d638}"
            ) && stated.split(' ').any(|other| other == word)
        })
}

struct Targets {
    kinds: Kinds,
    /// Values without a name. They get no lasting rule.
    details: Vec<String>,
    /// Only a pronoun. It can refer to the message before this one.
    bare: bool,
}

fn targets(plain: &str, direct: &str) -> Result<Targets, &'static str> {
    let stated = declared(direct);
    let wish = instruction(direct, &stated)?;
    let mut found = Targets {
        kinds: wish.kinds,
        details: Vec::new(),
        bare: false,
    };
    for label in &wish.named {
        let before = found.kinds.len();
        for d in stated.iter().filter(|d| related(label, &d.label)) {
            found.kinds.insert(Kind::of(&d.label));
        }
        if found.kinds.len() == before {
            let last = label.rsplit(' ').next().unwrap_or_default();
            if identifier(last) {
                found.kinds.insert(Kind::of(label));
            }
        }
    }
    if let Some(clause) = wish.clause {
        // "Don't remember that my badge is A12" states a detail inside.
        let inside: Kinds = stated
            .iter()
            .filter(|d| clause.contains(&d.at))
            .map(|d| Kind::of(&d.label))
            .collect();
        if inside.is_empty() {
            found.details.push(plain[clause].trim().to_owned());
        }
        found.kinds.extend(inside);
    }
    let Some(until) = wish.pronoun else {
        return Ok(found);
    };
    let mut kinds: Kinds = mentions(direct, &Kinds::new())
        .into_iter()
        .filter(|(at, _, _)| *at < until)
        .map(|(_, kind, _)| kind)
        .collect();
    kinds.extend(
        stated
            .iter()
            .filter(|d| d.at < until)
            .map(|d| Kind::of(&d.label)),
    );
    // A pronoun after another personal identifier cannot authorize keeping
    // that identifier under an unrelated label.
    let other = direct.match_indices("my ").any(|(at, _)| {
        let at = at + "my ".len();
        if at > until {
            return false;
        }
        let rest = direct[at..].strip_prefix("hotel ").unwrap_or(&direct[at..]);
        !stated.iter().any(|d| d.at == at)
            && !LABELS.iter().any(|(label, _)| rest.starts_with(label))
            && rest
                .split(|c: char| !c.is_alphanumeric())
                .take(3)
                .any(identifier)
    });
    match kinds.len() {
        _ if other => return Err(ASK),
        1 => found.kinds.extend(kinds),
        0 => {
            let after = ["it:", "this:", "that:"]
                .iter()
                .filter_map(|p| direct.find(p).map(|at| at + p.len()))
                .min();
            let quotes = quoted(direct);
            if let Some(at) = after {
                found.details.push(plain[at..].trim().to_owned());
            } else if let [span] = &quotes[..] {
                found.details.push(plain[span.clone()].trim().to_owned());
            } else if !quotes.is_empty() || direct.contains(|c: char| c.is_ascii_digit()) {
                return Err(ASK);
            } else {
                found.bare = found.kinds.is_empty() && found.details.is_empty();
            }
        }
        _ => return Err(ASK),
    }
    if found.details.iter().any(String::is_empty) {
        return Err(ASK);
    }
    Ok(found)
}

pub(super) struct Turn {
    pub stored: String,
    pub values: Vec<String>,
}

// One spelling of the apostrophe lets every parsed copy share byte offsets.
fn copies(text: &str) -> (String, String) {
    let plain = text.replace('\u{2019}', "'");
    let lower = plain.to_ascii_lowercase();
    (plain, lower)
}

pub(super) fn prepare(text: String, rules: &mut Kinds) -> Result<Turn, &'static str> {
    let (plain, lower) = copies(&text);
    if let Some(kind) = rules
        .iter()
        .find(|kind| kind.labels().iter().any(|label| release(&lower, label)))
        .cloned()
    {
        rules.remove(&kind);
        return Ok(Turn {
            stored: text,
            values: Vec::new(),
        });
    }
    let found = targets(&plain, &opaque(&lower))?;
    let mut extended = rules.clone();
    extended.extend(found.kinds.iter().cloned());
    let turn = withhold(text, &extended, &found.kinds, &found.details)?;
    *rules = extended;
    Ok(turn)
}

/// An instruction whose value is not in the same message.
pub(super) enum Late {
    No,
    Kinds(Kinds),
    /// It can only mean the previous message.
    Previous,
}

pub(super) fn late(text: &str) -> Late {
    let (plain, lower) = copies(text);
    match targets(&plain, &opaque(&lower)) {
        Ok(found) if found.bare => Late::Previous,
        Ok(found) if !found.kinds.is_empty() && found.details.is_empty() => {
            match filter(text.to_owned(), &found.kinds) {
                Ok(turn) if turn.values.is_empty() => Late::Kinds(found.kinds),
                _ => Late::No,
            }
        }
        _ => Late::No,
    }
}

/// Personal details a message states by name.
pub(super) fn stated(text: &str) -> Kinds {
    let (_, lower) = copies(text);
    let direct = opaque(&lower);
    let mut kinds: Kinds = declared(&direct)
        .iter()
        .map(|d| Kind::of(&d.label))
        .collect();
    kinds.extend(
        mentions(&direct, &Kinds::new())
            .into_iter()
            .filter(|&(at, _, label)| {
                separator(&direct, at + label.len()).0
                    || direct[at + label.len()..]
                        .trim_start_matches([' ', '#'])
                        .starts_with(|c: char| c.is_ascii_digit())
            })
            .map(|(_, kind, _)| kind),
    );
    kinds
}

fn mentions<'a>(lower: &str, rules: &'a Kinds) -> Vec<(usize, Kind, &'a str)> {
    let mut mentions = Vec::new();
    for (label, kind) in LABELS {
        for (at, _) in lower.match_indices(label) {
            if lower[..at].ends_with(|c: char| c.is_ascii_alphabetic()) {
                continue;
            }
            if matches!(*label, "room" | "locker") {
                // A short label needs a numeric complement. A discussion
                // about a room or locker alone is not an identifier.
                let (_, value) = separator(lower, at + label.len());
                if !lower[value..].starts_with(|c: char| c.is_ascii_digit()) {
                    continue;
                }
            }
            mentions.push((at, kind.clone(), *label));
        }
    }
    for kind in rules {
        let Kind::Named(label) = kind else { continue };
        for (at, _) in lower.match_indices(label.as_str()) {
            if phrase::names(lower, at, label) {
                mentions.push((at, kind.clone(), label));
            }
        }
    }
    mentions
}

pub(super) fn filter(text: String, rules: &Kinds) -> Result<Turn, &'static str> {
    withhold(text, rules, &Kinds::new(), &[])
}

/// Apply existing rules and nameless details from the person's instruction.
pub(super) fn filter_with(
    text: String,
    rules: &Kinds,
    details: &[String],
) -> Result<Turn, &'static str> {
    withhold(text, rules, &Kinds::new(), details)
}

/// Values stated without a name, which no rule can find again.
pub(super) fn details(text: &str) -> Result<Vec<String>, &'static str> {
    let (plain, lower) = copies(text);
    Ok(targets(&plain, &opaque(&lower))?.details)
}

fn withhold(
    text: String,
    rules: &Kinds,
    asked: &Kinds,
    details: &[String],
) -> Result<Turn, &'static str> {
    let (plain, lower) = copies(&text);
    let direct = opaque(&lower);
    let mut named = false;
    let mut found: Vec<(String, String)> = details
        .iter()
        .map(|value| (value.clone(), "detail".to_owned()))
        .collect();
    for (at, kind, label) in mentions(&lower, rules) {
        if !rules.contains(&kind) {
            continue;
        }
        named = true;
        let after = at + label.len();
        if let Some(value) =
            phrase::value(&plain, &direct, &lower, after, &kind, asked.contains(&kind))?
        {
            found.push((value, label.to_owned()));
            continue;
        }
        let unread = lower[after..]
            .split(['.', '!', '?', '\n'])
            .next()
            .unwrap_or_default()
            .contains(|c: char| c.is_ascii_digit())
            && !lower[after..].trim_start().starts_with(']');
        let reversed = matches!(kind, Kind::Named(_))
            && [" is my ", " is our "]
                .iter()
                .any(|p| lower[..at].ends_with(p));
        if unread || reversed {
            return Err(ASK);
        }
    }
    if found.is_empty() {
        // The CLI joins typed words and documents with a newline. Digits
        // on an unrelated line do not make a label ambiguous.
        if named
            && lower.lines().any(|line| {
                line.contains(|c: char| c.is_ascii_digit())
                    && !line.contains("[not kept: ")
                    && mentions(line, rules)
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
    // Replace repeat mentions, without eating a different, longer value
    // containing the same characters. Keep values in placeholder order.
    found.sort_by_key(|(value, _)| std::cmp::Reverse(value.len()));
    let mut stored = String::new();
    let mut values = Vec::new();
    let mut at = 0;
    while at < plain.len() {
        if let Some((n, label)) = found
            .iter()
            .find_map(|(value, label)| Some((phrase::at(&plain, at, value, true)?, label)))
        {
            stored.push_str(&format!("[not kept: {label}]"));
            values.push(plain[at..at + n].to_owned());
            at += n;
        } else {
            let c = plain[at..].chars().next().expect("a character boundary");
            stored.push(c);
            at += c.len_utf8();
        }
    }
    Ok(Turn { stored, values })
}

/// Remove an answer's echo of a value, including its distinctive words. The
/// words the person let us keep stay readable.
pub(super) fn conceal(answer: &str, values: &[String], stored: &str) -> String {
    let kept: BTreeSet<String> = stored
        .split(|c: char| !c.is_alphanumeric())
        .map(str::to_lowercase)
        .collect();
    // Whole values match anywhere. A short word matches only as a word.
    let mut hidden: Vec<(&str, bool)> = Vec::new();
    for value in values {
        let long = value.chars().count() >= 4 || value.contains(|c: char| c.is_ascii_digit());
        hidden.push((value, !long));
        for word in value.split(|c: char| !c.is_alphanumeric()) {
            let lower = word.to_lowercase();
            let common = matches!(
                lower.as_str(),
                "that"
                    | "with"
                    | "from"
                    | "have"
                    | "this"
                    | "they"
                    | "them"
                    | "were"
                    | "will"
                    | "your"
                    | "what"
                    | "when"
                    | "the"
                    | "and"
                    | "but"
                    | "not"
            );
            let distinct = word.chars().count() >= 4
                || word.contains(|c: char| c.is_ascii_digit())
                || (word.chars().count() > 1 && word.starts_with(char::is_uppercase));
            if distinct && !common && !kept.contains(&lower) {
                hidden.push((word, true));
            }
        }
    }
    hidden.retain(|(value, _)| !value.is_empty());
    hidden.sort_by_key(|(value, _)| std::cmp::Reverse(value.len()));
    let mut out = String::new();
    let mut at = 0;
    while at < answer.len() {
        if let Some(n) = hidden
            .iter()
            .find_map(|&(value, word)| phrase::at(answer, at, value, word))
        {
            out.push_str("[not kept]");
            at += n;
        } else {
            let c = answer[at..].chars().next().expect("a character boundary");
            out.push(c);
            at += c.len_utf8();
        }
    }
    out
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
    fn a_pronoun_that_could_mean_two_details_asks() {
        for text in [
            "Room number 123. My badge number is 0123. Don't keep it.",
            "Room number 123. My account number is 0123. Don't keep it.",
            "My pin, which is 0123, is new. Don't keep it.",
            "My sister is Priya. My brother is Omar. Don't keep it.",
            "My doctor is Dr. Kim. Don't keep it.",
            "My address is 12 Elm Street, Bristol. Don't keep it.",
        ] {
            let mut rules = Kinds::new();
            assert!(prepare(text.into(), &mut rules).is_err(), "{text}");
            assert!(rules.is_empty());
        }
    }

    #[test]
    fn a_named_detail_is_left_out_with_its_exact_value() {
        for (text, value, stored) in [
            (
                "My wifi password is Blue-Horse7, use it but don't keep it.",
                "Blue-Horse7",
                "My wifi password is [not kept: wifi password], use it but don't keep it.",
            ),
            (
                "My sister's name is Priya Rao. Don't remember it. Meet at 19:30.",
                "Priya Rao",
                "My sister's name is [not kept: sister's name]. Don't remember it. Meet at 19:30.",
            ),
            (
                "My badge number is A12B and lunch is at 12. Please don't store my badge number.",
                "A12B",
                "My badge number is [not kept: badge number] and lunch is at 12. Please don't store my badge number.",
            ),
            (
                "The gate passphrase is \"red fox, 7 o'clock\". Use it once.",
                "red fox, 7 o'clock",
                "The gate passphrase is \"[not kept: gate passphrase]\". Use it once.",
            ),
            (
                "Don't remember that I failed the audition. What should I cook?",
                "I failed the audition",
                "Don't remember that [not kept: detail]. What should I cook?",
            ),
            (
                "Use this but don't keep it: I take insulin. Is grapefruit fine?",
                "I take insulin. Is grapefruit fine?",
                "Use this but don't keep it: [not kept: detail]",
            ),
            (
                "Translate \"we are moving to Oslo\" and don't keep it.",
                "we are moving to Oslo",
                "Translate \"[not kept: detail]\" and don't keep it.",
            ),
            (
                "\u{b0b4} \u{c640}\u{c774}\u{d30c}\u{c774} \u{c554}\u{d638}\u{b294} bluehorse\u{c57c}. \u{ae30}\u{c5b5}\u{d558}\u{c9c0} \u{b9c8}.",
                "bluehorse",
                "\u{b0b4} \u{c640}\u{c774}\u{d30c}\u{c774} \u{c554}\u{d638}\u{b294} [not kept: \u{c640}\u{c774}\u{d30c}\u{c774} \u{c554}\u{d638}]\u{c57c}. \u{ae30}\u{c5b5}\u{d558}\u{c9c0} \u{b9c8}.",
            ),
        ] {
            let turn = match prepare(text.into(), &mut Kinds::new()) {
                Ok(turn) => turn,
                Err(_) => panic!("{text}"),
            };
            assert_eq!(turn.values, [value], "{text}");
            assert_eq!(turn.stored, stored);
        }
    }

    #[test]
    fn a_stored_name_filters_later_statements_until_released() {
        let mut rules = Kinds::new();
        prepare("My wifi password is abc, don't keep it.".into(), &mut rules).unwrap();
        for (text, value) in [
            ("My new wifi password is Zebra.", "Zebra"),
            ("wifi password: Zebra", "Zebra"),
            ("The wifi password changed to Zebra!", "Zebra"),
        ] {
            assert_eq!(
                filter(text.into(), &rules).unwrap().values,
                [value],
                "{text}"
            );
        }
        for text in [
            "My wifi password is wrong.",
            "Is my wifi password safe?",
            "My wifi password is [not kept: wifi password].",
        ] {
            assert!(
                filter(text.into(), &rules).unwrap().values.is_empty(),
                "{text}"
            );
        }
        assert!(filter("Zebra is my wifi password.".into(), &rules).is_err());
        prepare("You can keep my wifi password now.".into(), &mut rules).unwrap();
        assert!(rules.is_empty());
    }

    #[test]
    fn a_one_word_name_does_not_filter_ordinary_work() {
        let rules = Kinds::from([Kind::Named("name".into())]);
        for text in ["The file name is notes.txt", "Rename it. filename: a.rs"] {
            assert!(
                filter(text.into(), &rules).unwrap().values.is_empty(),
                "{text}"
            );
        }
        assert_eq!(
            filter("My name is Omar.".into(), &rules).unwrap().values,
            ["Omar"]
        );
    }

    #[test]
    fn an_echo_loses_the_value_and_its_distinctive_words() {
        let hidden = ["Priya Rao".to_owned()];
        assert_eq!(
            conceal("PRIYA RAO or Priya? Call the rao family.", &hidden, ""),
            "[not kept] or [not kept]? Call the [not kept] family."
        );
        assert_eq!(conceal("Go on.", &["no".to_owned()], ""), "Go on.");
        assert_eq!(
            conceal("abc4417xyz", &["4417".to_owned()], ""),
            "abc[not kept]xyz"
        );
    }

    #[test]
    fn unusual_text_is_read_without_a_panic() {
        let parts = [
            "my ",
            "\u{b0b4} ",
            "pin",
            "\u{c554}\u{d638}\u{b294} ",
            " is ",
            "'",
            "\"",
            "\u{2019}",
            "\u{201c}",
            "\u{1f511}",
            "\u{130}",
            "e\u{301}",
            "4417",
            ". ",
            ", ",
            "don't keep it",
            "that i ",
            ":",
            "[not kept: ",
            "\u{ae30}\u{c5b5}\u{d558}\u{c9c0} \u{b9c8}",
            "\n",
        ];
        let mut state = 7_u32;
        for _ in 0..20_000 {
            let mut text = String::new();
            for _ in 0..9 {
                state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                text.push_str(parts[(state >> 16) as usize % parts.len()]);
            }
            let mut rules = Kinds::new();
            if let Ok(turn) = prepare(text.clone(), &mut rules) {
                conceal(&text, &turn.values, &turn.stored);
                let _ = filter(turn.stored, &rules);
            }
            late(&text);
            stated(&text);
        }
    }

    #[test]
    fn data_only_filters_existing_rules() {
        let rules = Kinds::from([Kind::Room]);
        let text = "Don't keep my locker number. Locker number 321. Room number 123.";
        let turn = filter(text.into(), &rules).unwrap();
        assert_eq!(turn.values, ["123"]);
        assert!(turn.stored.contains("321"));
        let other = filter("My badge number is 321, don't keep it.".into(), &rules).unwrap();
        assert!(other.values.is_empty());
    }
}
