// SPDX-License-Identifier: AGPL-3.0-only
//! Deliberately bounded grammar. A person names a detail in their own words
//! and the core binds the instruction to exactly that value, or says it could not. Only a
//! whole, affirmative release changes the rule back. Never infer an exclusion
//! value from nearby dates or times.
use super::{
    claims,
    refusal::{elsewhere, korean_place, refused},
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

mod phrase;
pub(super) use phrase::sentences;
use phrase::{
    Declared, NEGATIONS, WISHES, connected, declared, filler, lead, opaque, quoted, sentence_end,
    separator,
};

/// The stored rule holds only the name of a detail, never its value.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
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

/// An exclusion was requested but its value could not be isolated.
/// The caller must not submit or record the message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Unclear;

impl Turn {
    pub(super) fn whole(stored: String) -> Self {
        Self {
            stored,
            values: Vec::new(),
            echoes: Vec::new(),
            unsure: false,
            kinds: Kinds::new(),
            message: None,
        }
    }
}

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
            | "combo"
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

/// A clear task, which is not a statement about the person.
fn task(clause: &str) -> bool {
    let clause = connected(clause);
    if clause.starts_with("call me ") {
        return false;
    }
    let clause = ["i think ", "i guess ", "i believe "]
        .iter()
        .find_map(|p| clause.strip_prefix(p))
        .unwrap_or(clause);
    let mut words = clause.split(|c: char| !c.is_alphanumeric() && c != '\'');
    let first = words.next().unwrap_or_default();
    let personal = std::iter::once(first).chain(words).any(|w| {
        matches!(
            w,
            "i" | "i'm"
                | "i've"
                | "i'd"
                | "i'll"
                | "my"
                | "our"
                | "we"
                | "we're"
                | "he"
                | "she"
                | "\u{b0b4}"
                | "\u{b098}"
                | "\u{c81c}"
                | "\u{b098}\u{b294}"
        )
    });
    !personal
        && (matches!(
            first,
            "write"
                | "create"
                | "make"
                | "generate"
                | "draft"
                | "run"
                | "fix"
                | "show"
                | "print"
                | "build"
                | "add"
                | "update"
                | "read"
                | "find"
                | "list"
                | "explain"
                | "compute"
                | "calculate"
                | "summarize"
                | "summarise"
                | "translate"
                | "draw"
                | "test"
                | "try"
                | "refactor"
                | "rename"
                | "delete"
                | "remove"
                | "catch"
                | "format"
                | "clean"
                | "meet"
                | "call"
                | "remind"
                | "parse"
                | "validate"
                | "verify"
                | "hash"
                | "encrypt"
                | "render"
                | "load"
                | "fetch"
                | "implement"
                | "convert"
                | "replace"
                | "rewrite"
                | "review"
                | "check"
                | "open"
                | "send"
                | "bring"
        ) || clause.starts_with("switch to ")
            || claims::work(clause)
            || [
                "\u{c918}",
                "\u{c138}\u{c694}",
                "\u{c918}\u{c694}",
                "\u{b77c}",
            ]
            .iter()
            .any(|p| {
                clause
                    .trim_end_matches(['.', '!', '?', '\n', ' '])
                    .ends_with(p)
            }))
}

/// What a statement shows about the person who makes it.
#[derive(PartialEq, Eq)]
enum About {
    Work,
    /// Neither the person nor the work is named.
    Unknown,
    Person,
}

/// Whether "don't keep it" can be about these words. "The comment is outdated"
/// says nothing about a person.
fn private(part: &str) -> bool {
    about(part) != About::Work
}

/// Whether some statement clearly holds a detail about the person.
pub(super) fn personal(text: &str) -> bool {
    let (_, lower) = copies(text);
    sentences(&opaque(&lower))
        .iter()
        .any(|(_, part)| !filler(part) && about(part) == About::Person)
}

/// "Do not store the results" in Korean is about a program.
pub(super) fn program_noun(before: &str) -> bool {
    !before.contains(|c: char| c.is_ascii_digit())
        && before
            .split_whitespace()
            .any(|w| phrase::korean_work(phrase::korean_label(w)))
}

/// Whether the sentence says something of this word instead of giving its value.
fn program(part: &str, word: &str) -> bool {
    let after = word.as_ptr() as usize - part.as_ptr() as usize + word.len();
    let (joins, start) = separator(part, after);
    phrase::remark(part, part, start, word, (joins, false))
}

fn about(part: &str) -> About {
    let words: Vec<&str> = part
        .split(|c: char| !c.is_alphanumeric() && c != '\'')
        .filter(|w| !w.is_empty())
        .collect();
    // "The exit code is 137" and "Build number: 48213" report on a program.
    let report = (0..words.len()).any(|at| {
        let mut name = words[..at].to_vec();
        name.push(phrase::korean_label(words[at]));
        phrase::technical(&name)
    });
    let digits = part.contains(|c: char| c.is_ascii_digit());
    // "My tests are flaky" is about work too.
    let ours = |at: usize| {
        matches!(words[at], "my" | "our")
            && words.get(at + 1).is_some_and(|w| {
                // "My code is slow" is about a program, and "my code is 4417" is not.
                claims::work_word(w) || *w == "code" && program(part, w)
            })
            || matches!(words[at], "\u{b0b4}" | "\u{c81c}" | "\u{c6b0}\u{b9ac}")
                && !digits
                && (words.get(at + 1)).is_some_and(|w| phrase::korean_work(phrase::korean_label(w)))
    };
    let code = words
        .windows(2)
        .any(|w| w[1] == "code" && program(part, w[1]));
    let thing = matches!(
        words.first(),
        Some(&"the" | &"this" | &"these" | &"those" | &"a" | &"an" | &"\u{c774}")
    ) || (!words.is_empty() && ours(0));
    // "I added a debug print" is work. "I failed my exam" is not.
    let built = words.windows(2).any(|w| {
        w[0] == "i"
            && matches!(
                w[1],
                "refactored"
                    | "tried"
                    | "added"
                    | "wrote"
                    | "fixed"
                    | "changed"
                    | "removed"
                    | "renamed"
                    | "implemented"
                    | "updated"
                    | "moved"
                    | "pushed"
                    | "merged"
            )
    });
    let made = (built || claims::work(part))
        && words
            .iter()
            .any(|w| matches!(*w, "a" | "an" | "the" | "this" | "that"));
    let personal = (0..words.len()).any(|at| match words[at] {
        "i" | "i'm" | "i've" => !made,
        "my" | "our" => !ours(at),
        "we" => !made,
        "me" | "us" | "he" | "she" | "his" | "her" | "remember" => true,
        "\u{b098}" | "\u{b0b4}" | "\u{b09c}" | "\u{c800}" | "\u{c81c}" => !ours(at),
        _ => false,
    });
    // "The wifi is BlueHorse7" shows a value without a known name.
    let shown = !claims::work(part)
        && !report
        && !code
        && words.iter().any(|w| {
            let digits = w.chars().filter(char::is_ascii_digit).count();
            digits > 3 || (digits > 0 && w.len() > 4 && digits < w.len())
        });
    let named = words.iter().enumerate().any(|(at, word)| {
        let after = word.as_ptr() as usize - part.as_ptr() as usize + word.len();
        let (joins, start) = separator(part, after);
        // "The gate code is four four one seven" has its own name.
        let bare = at < 2;
        identifier(word)
            && !report
            && joins
            && !phrase::remark(
                part,
                part,
                start,
                if bare { word } else { "name" },
                (true, bare),
            )
    });
    if task(part) {
        About::Work
    } else if personal || shown || named {
        About::Person
    } else if thing || made || report {
        About::Work
    } else {
        About::Unknown
    }
}

/// What stands beside an instruction not to keep something.
pub(super) enum Beside {
    Nothing,
    Tasks,
    Things,
    Private,
}

pub(super) fn beside(text: &str) -> Beside {
    let (_, lower) = copies(text);
    let direct = opaque(&lower);
    let Ok(wish) = instruction(&direct, &declared(&direct)) else {
        return Beside::Private;
    };
    let mut others = wish.others(&direct, 0);
    others.retain(|(_, part)| !refused(part));
    if others.is_empty() {
        Beside::Nothing
    } else if others.iter().any(|(_, part)| private(part)) {
        Beside::Private
    } else if others.iter().all(|(_, part)| task(part)) {
        Beside::Tasks
    } else {
        Beside::Things
    }
}

/// What a direct instruction points at, before any value is read.
#[derive(Default)]
struct Wish {
    /// A pronoun can only refer to details stated before this offset.
    pronoun: Option<(usize, Reference)>,
    kinds: Kinds,
    named: Vec<String>,
    /// A clause the person wants left out, as a byte range.
    clause: Option<std::ops::Range<usize>>,
    /// The detail follows the instruction, as in "don't keep this: ...".
    inline: Option<usize>,
    /// Where each instruction is, to tell it apart from other statements.
    spans: Vec<std::ops::Range<usize>>,
}

impl Wish {
    /// What the person says besides the instructions, from this offset on.
    fn others<'a>(&self, direct: &'a str, from: usize) -> Vec<(usize, &'a str)> {
        let mut parts = Vec::new();
        for (base, sentence) in sentences(direct) {
            let end = base + sentence.len();
            let mut at = base.max(from);
            for span in self.spans.iter().filter(|s| s.start < end && base < s.end) {
                if at < span.start {
                    parts.push((at, &direct[at..span.start]));
                }
                at = at.max(span.end);
            }
            if at < end {
                parts.push((at, &direct[at..end]));
            }
        }
        parts.retain(|(_, part)| !filler(part));
        parts
    }
}

/// The words after "it" show that it is the object of "keep". In "don't keep
/// it short" and "don't store it in a global" it is not a detail.
pub(super) fn refers(rest: &str) -> bool {
    let rest = rest.trim_start();
    let mut words = rest.split(|c: char| !c.is_alphanumeric() && c != '\'');
    let first = words.next().unwrap_or_default();
    let next = words.next().unwrap_or_default();
    match first {
        "" => true,
        adverb if adverb.ends_with("ly") => true,
        "after" | "anywhere" | "please" | "once" | "afterwards" | "for" | "detail" | "one"
        | "and" | "but" | "so" | "just" | "or" | "around" | "though" | "permanently"
        | "forever" | "thanks" | "thank" | "ok" | "okay" | "either" | "at" | "because"
        | "since" | "now" => true,
        "in" | "on" | "to" => {
            matches!(
                next,
                "memory" | "mind" | "your" | "our" | "my" | "record" | "file"
            ) || (matches!(next, "the" | "this")
                && matches!(
                    words.next().unwrap_or_default(),
                    "record" | "conversation" | "history" | "chat" | "journal"
                ))
        }
        _ => false,
    }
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

fn korean(sentence: &str, base: usize, end: usize, wish: &mut Wish) -> Result<(), Unclear> {
    let Some(subject) = phrase::korean_subject(sentence) else {
        return Ok(());
    };
    let (listed, subject) = subject
        .rsplit_once([',', '\u{ff0c}'])
        .map_or(("", subject.trim()), |(a, b)| (a, b.trim()));
    let start = subject.as_ptr() as usize - sentence.as_ptr() as usize;
    wish.spans.push(base + start..end);
    if korean_place(&format!("{subject} ")) {
        return Ok(());
    }
    // Two names in one instruction, joined by "and" or a comma.
    let both = subject.split(' ').rev().skip(1).any(|word| {
        [
            "\u{d558}\u{ace0}",
            "\u{c774}\u{b791}",
            "\u{b791}",
            "\u{c640}",
            "\u{acfc}",
            "\u{c774}\u{b098}",
            "\u{b098}",
            "\u{bc0f}",
        ]
        .iter()
        .any(|join| word.ends_with(join))
            && identifier(word)
    });
    if both || (identifier(listed.trim()) && !listed.contains(|c: char| c.is_ascii_digit())) {
        return Err(Unclear);
    }
    let label = phrase::korean_label(subject);
    let label = ["\u{adf8} ", "\u{c774} "]
        .iter()
        .find_map(|p| label.strip_prefix(p))
        .unwrap_or(label);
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
        wish.pronoun = Some((end, Reference::One));
    } else if let Some((_, kind, _)) = mentions(subject, &Kinds::new()).pop() {
        wish.kinds.insert(kind);
    } else if label.split(' ').count() <= 4 {
        wish.named.push(label.to_owned());
    }
    Ok(())
}

const KEEP: [&str; 14] = [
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
    "write ",
    "note ",
    "hold on to ",
    "hold onto ",
];

fn instruction(direct: &str, declared: &[Declared]) -> Result<Wish, Unclear> {
    let mut wish = Wish::default();
    let mut loose = Vec::new();
    for (base, sentence) in sentences(direct) {
        if sentence.trim_start().starts_with('>') {
            continue;
        }
        let inset = sentence.len() - sentence.trim_start().len();
        let sentence = sentence.trim_end_matches(['.', '!', '?', ';', '\n', ' ', '\u{3002}']);
        let end = base + sentence.len();
        korean(sentence.trim_start(), base + inset, end, &mut wish)?;
        // Two instructions in one sentence each count. Read them in order.
        let mut commands: Vec<(usize, &str, &str)> = WISHES
            .iter()
            .chain(&NEGATIONS)
            .flat_map(|p| sentence.match_indices(p))
            .filter(|&(at, _)| !sentence[..at].ends_with(|c: char| c.is_alphanumeric() || c == '_'))
            .filter_map(|(at, p)| {
                let rest = connected(&sentence[at + p.len()..]);
                let (verb, object) = KEEP
                    .iter()
                    .find_map(|verb| Some((*verb, rest.strip_prefix(verb)?)))?;
                // Leave out the subject of "I don't want you to".
                let start = if WISHES.contains(&p) {
                    let before = sentence[..at].trim_end();
                    let before = before.strip_suffix(" would").unwrap_or(before);
                    let before = before.strip_suffix("'d").unwrap_or(before);
                    ["i", "we", "you"]
                        .iter()
                        .find_map(|own| before.strip_suffix(own))
                        .filter(|rest| !rest.ends_with(char::is_alphanumeric))
                        .map_or(at, str::len)
                } else {
                    at
                };
                Some((start, verb, object))
            })
            .collect();
        commands.sort_by_key(|(at, _, _)| *at);
        for (at, verb, object) in commands {
            let (before, separate) = lead(&sentence[..at]);
            let word = before
                .rsplit(|c: char| !c.is_alphanumeric() && c != '\'')
                .next()
                .unwrap_or_default();
            // Reported words and "I don't keep it" do not instruct anyone.
            if matches!(
                word,
                "said" | "says" | "told" | "tells" | "say" | "asked" | "wrote"
            ) || (!separate
                && matches!(
                    word,
                    "i" | "we" | "you" | "they" | "he" | "she" | "who" | "people" | "to" | "that"
                ))
            {
                continue;
            }
            let states = before.contains(|c: char| c.is_ascii_digit())
                || declared
                    .iter()
                    .any(|d| d.at >= base && d.at < base + before.len())
                || before.ends_with('_');
            if !before.is_empty() && !separate && !states {
                continue;
            }
            read_object(
                direct,
                declared,
                &mut wish,
                &mut loose,
                (base + at..end, verb, object),
            )?;
        }
    }
    // Without an owner, "the password" is a detail only when the person asks
    // for nothing else. "Never store the password. Fix login.rs" is work.
    let others = wish.others(direct, 0);
    if others.is_empty() {
        wish.named.append(&mut loose);
    } else if !loose.is_empty()
        && others.iter().any(|(_, part)| {
            let part = connected(part);
            ["it's ", "it is "].iter().any(|p| part.starts_with(p)) && !claims::work(part)
        })
    {
        // "Don't save the wifi password. It's Blue-Horse7."
        return Err(Unclear);
    }
    // "Use it once" asks for the same treatment when one detail is stated.
    if declared.len() == 1
        && let Some(at) = [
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
        .filter_map(|phrase| direct.rfind(phrase))
        .max()
        && wish.pronoun.is_none_or(|(before, _)| before < at)
    {
        wish.pronoun = Some((at, Reference::One));
    }
    Ok(wish)
}

/// A list of fields in a software instruction names no personal values.
/// Keep the distinction local to this object: a file name elsewhere in the
/// prompt must not override a request about the conversation or memory.
fn program_fields(direct: &str, verb: &str, object: &str) -> bool {
    if !object.starts_with("the ")
        || object.contains(['=', ':'])
        || object.contains(|c: char| c.is_ascii_digit())
        || object.split_whitespace().any(|w| matches!(w, "my" | "our"))
    {
        return false;
    }
    if verb == "log " {
        return true;
    }
    if !matches!(verb, "save " | "store " | "keep " | "record " | "write ") {
        return false;
    }
    let words: Vec<_> = object.split_whitespace().collect();
    if let Some(at) = words
        .iter()
        .position(|w| matches!(*w, "in" | "into" | "on" | "to" | "for" | "as"))
    {
        let place = &words[at..];
        return elsewhere(place)
            && place
                .iter()
                .any(|w| matches!(*w, "database" | "db" | "disk") || claims::work_word(w));
    }
    words.last().is_some_and(|last| identifier(last))
        && words.iter().any(|w| matches!(*w, "and" | "or" | "nor"))
        && sentences(direct)
            .iter()
            .any(|(_, s)| task(s.trim()) && claims::work(s))
}

/// Decide what one "don't keep ..." instruction is about.
fn read_object(
    direct: &str,
    declared: &[Declared],
    wish: &mut Wish,
    loose: &mut Vec<String>,
    (span, verb, object): (std::ops::Range<usize>, &str, &str),
) -> Result<(), Unclear> {
    let object_at = object.as_ptr() as usize - direct.as_ptr() as usize;
    let first = object
        .split(|c: char| !c.is_alphanumeric() && c != '\'')
        .next()
        .unwrap_or_default();
    let after = &object[first.len()..];
    let after = match verb {
        "write " => after.strip_prefix(" down").unwrap_or(after),
        _ => after,
    };
    let next = after
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .trim_end_matches(|c: char| !c.is_alphanumeric());
    let points = matches!(first, "this" | "that");
    if matches!(first, "it" | "them" | "these" | "those") || points {
        if after.trim_start().starts_with(':') {
            wish.inline = Some(object_at + first.len() + after.find(':').unwrap_or_default() + 1);
            wish.spans.push(span.start..wish.inline.unwrap_or_default());
            return Ok(());
        }
        if refers(after)
            || (points
                && identifier(next)
                && refers(&after[after.find(next).unwrap_or_default() + next.len()..]))
        {
            // "Don't log it" is about program output.
            if verb != "log " {
                let reference = if matches!(first, "them" | "these" | "those") {
                    Reference::Plural
                } else {
                    Reference::One
                };
                wish.pronoun = Some((object_at, reference));
                let end = after
                    .find([',', '(', '\u{2014}'])
                    .map_or(span.end, |at| object_at + first.len() + at);
                wish.spans.push(span.start..end);
            }
            return Ok(());
        }
        if first == "that"
            && matches!(
                next,
                "i" | "i'm" | "i've" | "i'd" | "my" | "we" | "we're" | "our"
            )
        {
            let from = object_at + "that ".len();
            let until = sentence_end(direct, from);
            wish.clause = Some(from..until);
            wish.spans.push(span.start..until);
            return Ok(());
        }
    }
    wish.spans.push(span);
    let detail = ["my ", "our ", "the "]
        .iter()
        .find_map(|p| object.strip_prefix(p))
        .unwrap_or(object);
    let detail = detail.strip_prefix("hotel ").unwrap_or(detail);
    let none = Kinds::new();
    let first = mentions(detail, &none)
        .into_iter()
        .find(|&(at, _, _)| at == 0);
    let label = first
        .as_ref()
        .map_or_else(|| named(detail), |(_, _, label)| (*label).to_owned());
    if declared.is_empty() && program_fields(direct, verb, object) {
        return Ok(());
    }
    // One instruction for two details needs both values. Take them one by one.
    let rest = detail.get(label.len()..).unwrap_or_default().trim_start();
    if let Some((join, rest)) = ["and ", "or ", "nor ", ", "]
        .iter()
        .find_map(|p| Some((*p, rest.strip_prefix(p)?)))
    {
        let rest = ["my ", "our ", "the "]
            .iter()
            .find_map(|p| rest.strip_prefix(p))
            .unwrap_or(rest);
        let second = named(rest);
        let last = second.rsplit(' ').next().unwrap_or_default();
        // "wifi" is short for a stated "wifi password".
        let known = declared
            .iter()
            .any(|d| d.label.split(' ').any(|w| w == last));
        if second.split(' ').count() < 4
            && !last.is_empty()
            && (identifier(last) || known || matches!(join, "or " | "nor "))
        {
            return Err(Unclear);
        }
    }
    if let Some((_, kind, _)) = first {
        wish.kinds.insert(kind);
        return Ok(());
    }
    let personal = object.starts_with("my ") || object.starts_with("our ");
    let tail: Vec<&str> = detail
        .get(label.len()..)
        .unwrap_or_default()
        .split(|c: char| !c.is_alphanumeric() && c != '\'')
        .filter(|w| !w.is_empty())
        .collect();
    // "Don't store my API key in the repo" is work.
    if elsewhere(&tail) {
        return Ok(());
    }
    let last = label.rsplit(' ').next().unwrap_or_default();
    let known = declared
        .iter()
        .any(|d| relation(&label, &d.label) != Relation::Other);
    if known || (personal && identifier(last)) {
        if label.split(' ').count() > 4 {
            return Err(Unclear);
        }
        wish.named.push(label);
    } else if personal && !label.split(' ').any(claims::work_word) {
        return Err(Unclear);
    } else if matches!(
        last,
        "number" | "password" | "passcode" | "passphrase" | "pin" | "address"
    ) && refers(&detail[label.len()..])
    {
        loose.push(label);
    }
    Ok(())
}

#[derive(PartialEq, Eq)]
enum Relation {
    Same,
    Unsure,
    Other,
}

// "badge" and "badge number" are the same detail. "bank password" and "bank
// address" are not. "gym badge" and "work badge" may be, so ask.
fn relation(asked: &str, stated: &str) -> Relation {
    let generic = |word: &&str| {
        matches!(
            *word,
            "number"
                | "code"
                | "password"
                | "passcode"
                | "passphrase"
                | "pin"
                | "address"
                | "email"
                | "name"
                | "\u{bc88}\u{d638}"
                | "\u{be44}\u{bc00}\u{bc88}\u{d638}"
                | "\u{c554}\u{d638}"
                | "\u{c8fc}\u{c18c}"
                | "\u{c774}\u{b984}"
        )
    };
    let split = |label: &'_ str| -> (BTreeSet<String>, BTreeSet<String>) {
        let (nouns, own): (Vec<&str>, Vec<&str>) = label.split(' ').partition(generic);
        let set = |words: Vec<&str>| words.into_iter().map(str::to_owned).collect();
        (set(nouns), set(own))
    };
    if asked == stated || stated.ends_with(&format!(" {asked}")) {
        return Relation::Same;
    }
    let ((nouns, own), (other_nouns, other)) = (split(asked), split(stated));
    let alike = nouns.is_empty() || other_nouns.is_empty() || !nouns.is_disjoint(&other_nouns);
    if !alike {
        Relation::Other
    } else if !own.is_empty() && own.is_subset(&other) {
        Relation::Same
    } else if !own.is_disjoint(&other)
        || (other.is_empty() && !nouns.is_empty() && !nouns.contains("name"))
    {
        Relation::Unsure
    } else {
        Relation::Other
    }
}

struct Targets {
    kinds: Kinds,
    /// Values without a name. They get no lasting rule.
    details: Vec<String>,
    /// Only a pronoun. It can refer to the message before this one.
    bare: Option<Reference>,
    /// What "it" stands for ends here and began with this sentence.
    statement: Option<std::ops::Range<usize>>,
    spans: Vec<std::ops::Range<usize>>,
}

/// In "My therapist Priya is great" the name holds the value.
fn certain(plain: &str, direct: &str, d: &Declared) -> Result<Kind, Unclear> {
    let last = d.label.rsplit(' ').next().unwrap_or_default();
    let before = &direct[..d.at];
    // "The alarm code for my house is 4417" does not name the house.
    if [
        "for my ", "of my ", "at my ", "to my ", "for our ", "of our ",
    ]
    .iter()
    .any(|p| before.ends_with(p))
    {
        return Err(Unclear);
    }
    let (joins, start) = separator(direct, d.at + d.label.len());
    if joins && !identifier(last) && !phrase::plausible(plain, direct, start) {
        return Err(Unclear);
    }
    if d.last > d.at && !identifier(last) && plain[d.last..].starts_with(char::is_uppercase) {
        return Err(Unclear);
    }
    Ok(Kind::of(&d.label))
}

/// Whether the message says more than that something is not to be kept, such as
/// "Forget it, use the old image." A reason or a polite word is nothing more.
pub(super) fn mixed(text: &str) -> bool {
    let (_, lower) = copies(text);
    let direct = opaque(&lower);
    sentences(&direct).iter().any(|(_, sentence)| {
        // "Do not save it but show it" is one word in Korean.
        let sentence = sentence.replace("\u{b9d0}\u{ace0}", "\u{b9d0}\u{ace0},");
        let sentence = [" and ", " but ", " then ", " so "]
            .iter()
            .fold(sentence, |text, join| text.replace(join, ", "));
        sentence
            .split([',', '\u{ff0c}', ';', '\u{2014}', '\u{2013}', '(', ')', ':'])
            .any(|clause| phrase::further(clause))
    })
}

/// Whether the words hold a value that could be the detail itself. Only then
/// is an unclear request a reason to hold the whole message back.
pub(super) fn concrete(text: &str) -> bool {
    let (plain, lower) = copies(text);
    let (direct, unclosed) = phrase::mask_quotes(&lower);
    if unclosed {
        return true;
    }
    let spans = instruction(&direct, &[]).map_or_else(|_| Vec::new(), |wish| wish.spans);
    let inside = |at: usize| spans.iter().any(|span| span.contains(&at));
    // "My password is BlueHorse", and a name that stands in the label itself.
    let stated = |d: &Declared| {
        let last = d.label.rsplit(' ').next().unwrap_or_default();
        let (joins, start) = separator(&direct, d.at + d.label.len());
        let the = direct[..d.at].ends_with("the ");
        let named = d.last > d.at && plain[d.last..].starts_with(char::is_uppercase);
        named && !identifier(last)
            || joins
                && (identifier(last) || phrase::plausible(&plain, &direct, start))
                && !phrase::remark(&plain, &direct, start, last, (joins, the))
    };
    if declared(&direct)
        .iter()
        .chain(&phrase::theirs(&direct, direct.len()))
        .any(|d| !inside(d.at) && stated(d))
    {
        return true;
    }
    sentences(&direct).iter().any(|&(at, sentence)| {
        !claims::work(sentence)
            && about(sentence) == About::Person
            && !phrase::codes(&plain, &direct, at..at + sentence.len()).is_empty()
    })
}

/// Everything after "don't keep this:", except a closing question that does
/// not mention the person.
fn inline(plain: &str, direct: &str, from: usize) -> String {
    let mut all = sentences(&direct[from..]);
    while all.len() > 1
        && let Some((_, last)) = all.last()
        && (last.trim().is_empty()
            || (last.trim_end().ends_with('?')
                && !last.split(|c: char| !c.is_alphanumeric()).any(|w| {
                    matches!(w, "i" | "my" | "me" | "we" | "our" | "he" | "she" | "they")
                })))
    {
        all.pop();
    }
    let end = all.last().map_or(from, |(at, s)| from + at + s.len());
    let text = plain[from..end].trim();
    text.strip_suffix('.').unwrap_or(text).to_owned()
}

fn targets(plain: &str, direct: &str) -> Result<Targets, Unclear> {
    let mut stated = declared(direct);
    // "The code is hard to read" names no value.
    let valued = |d: &Declared| {
        let last = d.label.rsplit(' ').next().unwrap_or_default();
        let (joins, start) = separator(direct, d.at + d.label.len());
        let the = direct[..d.at].ends_with("the ");
        !joins || !phrase::remark(plain, direct, start, last, (joins, the))
    };
    stated.retain(valued);
    let mut wish = instruction(direct, &stated)?;
    let mut found = Targets {
        kinds: std::mem::take(&mut wish.kinds),
        details: Vec::new(),
        bare: None,
        statement: None,
        spans: wish.spans.clone(),
    };
    for label in &wish.named {
        let before = found.kinds.len();
        // A Korean name in the instruction itself looks like a statement.
        let own = |d: &Declared| wish.spans.iter().any(|span| span.contains(&d.at));
        for d in &stated {
            if !own(d) && relation(label, &d.label) == Relation::Same {
                found.kinds.insert(certain(plain, direct, d)?);
            }
        }
        if found.kinds.len() == before {
            if stated
                .iter()
                .any(|d| relation(label, &d.label) == Relation::Unsure)
            {
                return Err(Unclear);
            }
            let last = label.rsplit(' ').next().unwrap_or_default();
            if identifier(last) || matches!(last, "name" | "\u{c774}\u{b984}") {
                found.kinds.insert(Kind::of(label));
            }
        }
    }
    if let Some(from) = wish.inline {
        found.details.push(inline(plain, direct, from));
    }
    if let Some(clause) = wish.clause.clone() {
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
    if found.details.iter().any(String::is_empty) {
        return Err(Unclear);
    }
    let Some((until, reference)) = wish.pronoun else {
        return Ok(found);
    };
    let mut kinds = Kinds::new();
    let mut anchor = 0;
    for (at, kind, _) in mentions(direct, &Kinds::new()) {
        if at < until {
            kinds.insert(kind);
            anchor = anchor.max(at);
        }
    }
    for d in stated.iter().filter(|d| d.at < until) {
        kinds.insert(certain(plain, direct, d)?);
        anchor = anchor.max(d.at);
    }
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
    let other = other
        || phrase::theirs(direct, until)
            .iter()
            .any(|d| valued(d) && !stated.iter().any(|s| s.at == d.at));
    match kinds.len() {
        _ if other => return Err(Unclear),
        1 => {
            // A later statement can be what the person means instead.
            let from = sentence_end(direct, anchor);
            if wish
                .others(direct, from)
                .iter()
                .any(|&(at, part)| at < until && !task(part) && !part.trim_end().ends_with('?'))
            {
                return Err(Unclear);
            }
            let start = sentences(direct)
                .into_iter()
                .take_while(|(at, _)| *at <= anchor)
                .last()
                .map_or(0, |(at, _)| at);
            let end = wish
                .spans
                .iter()
                .find(|span| span.contains(&until))
                .map_or(until, |span| span.start);
            found.statement = Some(start..end.max(start));
            found.kinds.extend(kinds);
        }
        0 => {
            let quotes = quoted(direct);
            if let [span] = &quotes[..] {
                let value = phrase::quoted_value(plain, direct, span.clone())?;
                found.details.push(value.trim().to_owned());
            } else if !quotes.is_empty() {
                return Err(Unclear);
            } else {
                let others = wish.others(direct, 0);
                let code = |part: &str| part.contains(|c: char| c.is_ascii_digit());
                if others.iter().any(|(_, part)| {
                    private(part) || (task(part) && code(part) && !claims::work(part))
                }) {
                    // The core cannot tell which words to leave out.
                    return Err(Unclear);
                }
                if others.is_empty() && found.kinds.is_empty() && found.details.is_empty() {
                    found.bare = Some(reference);
                }
            }
        }
        _ => return Err(Unclear),
    }
    if found.details.iter().any(String::is_empty) {
        return Err(Unclear);
    }
    Ok(found)
}

/// Words that an answer must not record again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Echo {
    pub text: String,
    /// A value with no certain end can hold ordinary words. It is hidden only
    /// as a whole, so that those words stay readable elsewhere.
    whole: bool,
}

impl From<String> for Echo {
    fn from(text: String) -> Self {
        Self { text, whole: false }
    }
}

#[derive(Debug)]
pub(super) struct Turn {
    pub stored: String,
    pub values: Vec<String>,
    /// The values, and the codes in a value that has no certain end.
    pub echoes: Vec<Echo>,
    /// Some words the person may have meant are still in `stored`, or more
    /// than one value was left out.
    pub unsure: bool,
    /// The names whose values were left out.
    pub kinds: Kinds,
    /// The message, once the runtime has taken it.
    pub message: Option<u64>,
}

// One spelling of the apostrophe lets every parsed copy share byte offsets.
fn copies(text: &str) -> (String, String) {
    let plain = text.replace('\u{2019}', "'");
    let lower = plain.to_ascii_lowercase();
    (plain, lower)
}

/// Read the person's own words. An instruction the grammar cannot bind to a
/// value sets no rule and changes nothing beyond the rules already in force.
pub(super) fn prepare(text: String, rules: &mut Kinds) -> Result<Turn, Unclear> {
    let (plain, lower) = copies(&text);
    if let Some(kind) = rules
        .iter()
        .find(|kind| kind.labels().iter().any(|label| release(&lower, label)))
        .cloned()
    {
        rules.remove(&kind);
        return Ok(Turn::whole(text));
    }
    let (turn, extended) = instructed(&text, &plain, &lower, rules)?;
    *rules = extended;
    Ok(turn)
}

fn instructed(
    text: &str,
    plain: &str,
    lower: &str,
    rules: &Kinds,
) -> Result<(Turn, Kinds), Unclear> {
    let (direct, unclosed) = phrase::mask_quotes(lower);
    // An unfinished quote can hide the instruction that follows the value.
    if unclosed && refused(lower) {
        return Err(Unclear);
    }
    let found = targets(plain, &direct)?;
    let mut extended = rules.clone();
    extended.extend(found.kinds.iter().cloned());
    let turn = withhold(text.to_owned(), &extended, &found.kinds, &found.details)?;
    // Never report success while a value that the person meant stays.
    if unmet(plain, lower, &direct, &found, &turn) {
        return Err(Unclear);
    }
    Ok((turn, extended))
}

fn unmet(plain: &str, lower: &str, direct: &str, found: &Targets, turn: &Turn) -> bool {
    // "My locker is 4417 and the combo is 12-34-56" and "My locker number is
    // 4417 and I have diabetes" say more than the one detail.
    if let Some(range) = &found.statement
        && let Some(value) = copied(&turn.values).last()
    {
        let said = &plain[range.clone()];
        let after = said.find(value.as_str()).map_or(0, |at| at + value.len());
        if phrase::leftover(said, &copied(&turn.values))
            || phrase::clause(&said[after..].to_ascii_lowercase()).is_some()
        {
            return true;
        }
    }
    let mut wanted = found.kinds.difference(&turn.kinds).peekable();
    // "Don't save my email, a@example.com."
    if wanted.clone().flat_map(Kind::labels).any(|label| {
        lower.match_indices(label).any(|(at, _)| {
            plain[at + label.len()..]
                .strip_prefix(", ")
                .is_some_and(|rest| {
                    let word = rest.split_whitespace().next().unwrap_or_default();
                    word.starts_with(|c: char| c.is_uppercase() && word.len() > 1)
                        || word.contains(|c: char| c == '@' || c.is_ascii_digit())
                })
        })
    }) {
        return true;
    }
    // "Don't keep my password, it's Horse."
    if wanted.peek().is_some()
        && sentences(direct).iter().any(|(_, sentence)| {
            !task(sentence)
                && !claims::work(sentence)
                && (phrase::leftover(sentence, &[])
                    || [
                        "it's ",
                        "i'm ",
                        "i am ",
                        "\u{b098}\u{b294} ",
                        "\u{b09c} ",
                        "\u{c800}\u{b294} ",
                    ]
                    .iter()
                    .any(|p| sentence.trim_start().starts_with(p))
                    || sentence.contains(" it's ")
                    || sentence.contains(" it is "))
        })
    {
        return true;
    }
    let nothing = found.kinds.is_empty() && found.details.is_empty();
    let refused = nothing && found.bare.is_none() && refused(direct);
    // "My sister is pregnant. That shouldn't be saved."
    if refused
        && sentences(direct)
            .iter()
            .any(|(_, part)| !filler(part) && !self::refused(part) && private(part))
    {
        return true;
    }
    declared(direct).iter().any(|d| {
        let kind = Kind::of(&d.label);
        let meant = sentences(direct).iter().any(|(at, sentence)| {
            let end = at + sentence.len();
            !(*at..end).contains(&d.at)
                && sentence.contains(&d.label)
                && found.spans.iter().any(|s| s.start < end && *at < s.end)
        });
        let words = d.label.split(' ');
        let own = !lower[..d.at].ends_with("the ") && d.at > 0;
        (meant || (refused && (own || !words.clone().any(claims::work_word))))
            && !turn.kinds.contains(&kind)
            && states(plain, lower, direct, d, &kind)
    })
}

/// Whether a value follows this name.
fn states(plain: &str, lower: &str, direct: &str, d: &Declared, kind: &Kind) -> bool {
    let after = d.at + d.label.len();
    let (joins, start) = separator(lower, after);
    let last = d.label.rsplit(' ').next().unwrap_or_default();
    joins
        && (identifier(last) || phrase::plausible(plain, direct, start))
        && !phrase::remark(
            plain,
            direct,
            start,
            last,
            (joins, direct[..d.at].ends_with("the ")),
        )
        && !matches!(
            phrase::value(plain, direct, lower, after, kind, false),
            Ok(None)
        )
}

fn copied(values: &[String]) -> Vec<String> {
    values.iter().map(|value| copies(value).0).collect()
}

/// Only an explicit plural can select several earlier details.
#[derive(Clone, Copy)]
pub(super) enum Reference {
    One,
    Plural,
}

/// An instruction whose value is not in the same message.
pub(super) enum Late {
    No,
    Kinds(Kinds),
    /// It can only mean the previous message.
    Previous(Reference),
}

/// "The number" after "my locker number is 4417" means the locker number.
pub(super) fn resolve<'a>(kinds: Kinds, said: impl Iterator<Item = &'a str> + Clone) -> Kinds {
    kinds
        .into_iter()
        .map(|kind| {
            let Kind::Named(label) = &kind else {
                return kind;
            };
            let end = format!(" {label}");
            said.clone()
                .flat_map(stated)
                .find(|k| *k == kind || k.labels().iter().any(|l| l.ends_with(&end)))
                .unwrap_or(kind)
        })
        .collect()
}

pub(super) fn late(text: &str) -> Late {
    let (plain, lower) = copies(text);
    let direct = opaque(&lower);
    // One short sentence that the exact grammar does not read.
    let short = sentences(&direct).len() == 1 && direct.split_whitespace().count() < 12;
    match targets(&plain, &direct) {
        Ok(found)
            if found.kinds.is_empty()
                && found.details.is_empty()
                && found.bare.is_none()
                && short
                && !mixed(text)
                && (found.spans.is_empty() || !claims::work(&direct))
                && declared(&direct).is_empty()
                && refused(&direct) =>
        {
            Late::Previous(Reference::One)
        }
        Ok(Targets {
            bare: Some(reference),
            ..
        }) if !mixed(text) => Late::Previous(reference),
        Ok(found) if !found.kinds.is_empty() && found.details.is_empty() => {
            if filter(text.to_owned(), &found.kinds).values.is_empty() {
                Late::Kinds(found.kinds)
            } else {
                Late::No
            }
        }
        _ => Late::No,
    }
}

/// What a later "don't keep it" can mean in the message before it.
pub(super) enum Previous {
    Nothing,
    Kinds(Kinds),
    /// The request does not identify which earlier details to exclude.
    Unclear,
}

pub(super) fn previous(text: &str, reference: Reference) -> Previous {
    let (plain, lower) = copies(text);
    let direct = opaque(&lower);
    let mut all = Kinds::new();
    let mut values = BTreeSet::new();
    let mut nameless = false;
    for (at, sentence) in sentences(&direct) {
        let words = &plain[at..at + sentence.len()];
        if filler(sentence) || words.contains("[not kept: ") {
            continue;
        }
        let kinds = stated(words);
        if kinds.is_empty() {
            nameless |= private(sentence) && !sentence.trim_end().ends_with('?');
            continue;
        }
        let turn = filter(words.to_owned(), &kinds);
        if turn.unsure
            || phrase::leftover(words, &turn.values)
            || phrase::clause(sentence).is_some()
        {
            return Previous::Unclear;
        }
        all.extend(kinds);
        if matches!(reference, Reference::One) {
            values.extend(turn.values);
            if all.len() > 1 || values.len() > 1 {
                return Previous::Unclear;
            }
        }
    }
    // "I think we need 4 workers" names no detail to ask about.
    if all.is_empty() {
        Previous::Nothing
    } else if nameless {
        Previous::Unclear
    } else {
        Previous::Kinds(all)
    }
}

/// Personal details a message states by name.
fn stated(text: &str) -> Kinds {
    let (_, lower) = copies(text);
    let direct = opaque(&lower);
    let mut kinds: Kinds = declared(&direct)
        .iter()
        .filter(|d| !phrase::technical(&d.label.split(' ').collect::<Vec<_>>()))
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

pub(super) fn filter(text: String, rules: &Kinds) -> Turn {
    filter_with(text, rules, &[])
}

/// Apply existing rules and nameless details from the person's instruction.
pub(super) fn filter_with(text: String, rules: &Kinds, details: &[String]) -> Turn {
    let whole = text.clone();
    withhold(text, rules, &Kinds::new(), details).unwrap_or_else(|Unclear| Turn {
        unsure: true,
        ..Turn::whole(whole)
    })
}

/// Values stated without a name, which no rule can find again.
pub(super) fn details(text: &str) -> Result<Vec<String>, Unclear> {
    let (plain, lower) = copies(text);
    Ok(targets(&plain, &opaque(&lower))?.details)
}

/// A rule in force always leaves its value out, and takes the whole statement
/// if the value has no certain end. A name that this message asks about for the
/// first time (`asked`) must have a certain value instead.
fn withhold(
    text: String,
    rules: &Kinds,
    asked: &Kinds,
    details: &[String],
) -> Result<Turn, Unclear> {
    let (plain, lower) = copies(&text);
    let direct = opaque(&lower);
    let mut named = false;
    let mut kinds = Kinds::new();
    let mut found: Vec<(String, String)> = details
        .iter()
        .map(|value| (value.clone(), "detail".to_owned()))
        .collect();
    let mut echoes: Vec<Echo> = details.iter().cloned().map(Echo::from).collect();
    let mut unsure = false;
    for (at, kind, label) in mentions(&lower, rules) {
        if !rules.contains(&kind) {
            continue;
        }
        let after = at + label.len();
        // "room2.rs" is a file.
        let word = lower[at..].split_whitespace().next().unwrap_or_default();
        if lower[after..].starts_with(|c: char| c.is_ascii_digit()) && claims::work(word) {
            continue;
        }
        if matches!(kind, Kind::Named(_)) && !label.contains(' ') && !asked.contains(&kind) {
            let (joins, start) = separator(&lower, after);
            let stated = joins || phrase::owned(&lower, at);
            if !stated
                || phrase::remark(
                    &plain,
                    &direct,
                    start,
                    label,
                    (joins, direct[..at].ends_with("the ")),
                )
            {
                continue;
            }
        }
        if matches!(kind, Kind::Named(_))
            && !asked.contains(&kind)
            && !identifier(label.rsplit(' ').next().unwrap_or_default())
            && {
                let (joins, start) = separator(&lower, after);
                !joins && !phrase::plausible(&plain, &direct, start)
            }
        {
            continue;
        }
        let is_asked = asked.contains(&kind);
        let (joins, start) = separator(&lower, after);
        let owned = phrase::owned(&lower, at);
        if !is_asked && joins && phrase::described(&plain, &direct, start, &kind, owned) {
            continue;
        }
        named = true;
        match phrase::value(&plain, &direct, &lower, after, &kind, is_asked) {
            Ok(Some(value)) => {
                echoes.push(value.clone().into());
                found.push((value, label.to_owned()));
                kinds.insert(kind);
                continue;
            }
            Ok(None) => {}
            Err(Unclear) if is_asked => return Err(Unclear),
            Err(Unclear) => {
                let span = phrase::statement(&direct, start);
                let said = plain[span.clone()].trim();
                if !said.is_empty() {
                    unsure = true;
                    let codes = phrase::codes(&plain, &direct, span);
                    echoes.extend(codes.into_iter().map(Echo::from));
                    echoes.push(Echo {
                        text: said
                            .trim_end_matches(['.', '!', '?', ';', '\u{3002}'])
                            .to_owned(),
                        whole: true,
                    });
                    found.push((said.to_owned(), label.to_owned()));
                    kinds.insert(kind);
                    continue;
                }
            }
        }
        let unread = lower[after..]
            .split(['.', '!', '?', '\n', '\u{3002}'])
            .next()
            .unwrap_or_default();
        let unread = after..after + unread.len();
        let numbered = lower[unread.clone()].contains(|c: char| c.is_ascii_digit())
            && !lower[after..].trim_start().starts_with(']');
        let reversed = [" is my ", " is our "]
            .iter()
            .filter(|_| matches!(kind, Kind::Named(_)))
            .find_map(|p| lower[..at].strip_suffix(p))
            .filter(|before| {
                let start = sentences(before).last().map_or(0, |(at, _)| *at);
                !phrase::pointer(&before[start..])
            });
        if !numbered && reversed.is_none() {
            continue;
        }
        if is_asked {
            return Err(Unclear);
        }
        let mut spare = Vec::new();
        if numbered {
            spare = phrase::codes(&plain, &direct, unread);
        }
        // "Zebra is my wifi password."
        if let Some(before) = reversed {
            let start = sentences(before).last().map_or(0, |(at, _)| *at);
            let said = plain[start..before.len()].trim();
            if !said.is_empty() {
                spare.push(said.to_owned());
                kinds.insert(kind);
            }
        }
        unsure |= !spare.is_empty();
        echoes.extend(spare.iter().cloned().map(Echo::from));
        found.extend(spare.into_iter().map(|value| (value, label.to_owned())));
    }
    if found.is_empty() && named {
        // The CLI joins typed words and documents with a newline. Digits
        // on an unrelated line do not make a label ambiguous.
        let mut from = 0;
        for line in lower.split_inclusive('\n') {
            let span = from..from + line.len();
            from = span.end;
            if line.contains("[not kept: ") {
                continue;
            }
            let Some((_, kind, label)) = mentions(line, rules)
                .into_iter()
                .find(|(_, kind, _)| rules.contains(kind))
            else {
                continue;
            };
            let codes = phrase::codes(&plain, &direct, span);
            if codes.is_empty() {
                continue;
            }
            if asked.contains(&kind) {
                return Err(Unclear);
            }
            unsure = true;
            echoes.extend(codes.iter().cloned().map(Echo::from));
            found.extend(codes.into_iter().map(|value| (value, label.to_owned())));
        }
    }
    if found.is_empty() {
        return Ok(Turn {
            kinds,
            ..Turn::whole(text)
        });
    }
    // Replace repeat mentions, without eating a different, longer value
    // containing the same characters. Keep values in placeholder order.
    found.sort_by_key(|(value, _)| std::cmp::Reverse(value.len()));
    let mut stored = String::new();
    let mut values = Vec::new();
    let mut at = 0;
    // Work on the person's own characters, not on the parsed copy.
    while at < text.len() {
        if let Some((n, label)) = found
            .iter()
            .find_map(|(value, label)| Some((phrase::at(&text, at, value)?, label)))
        {
            stored.push_str(&format!("[not kept: {label}]"));
            values.push(text[at..at + n].to_owned());
            at += n;
        } else {
            let c = text[at..].chars().next().expect("a character boundary");
            stored.push(c);
            at += c.len_utf8();
        }
    }
    Ok(Turn {
        stored,
        values,
        echoes,
        unsure,
        kinds,
        message: None,
    })
}

/// Read keys and values in source order. A map would lose earlier fields
/// with the same key, even though the journal keeps the original bytes.
pub(super) fn holds(mut text: &str, values: &[String]) -> bool {
    if values.is_empty() {
        return false;
    }
    // Skip structure only between tokens. The decoder consumes a complete
    // string, including any escaped quotes or punctuation inside it.
    let separator = |c: char| c.is_ascii_whitespace() || "{}[],:".contains(c);
    text = text.trim_start_matches(separator);
    while !text.is_empty() {
        let mut tokens = serde_json::Deserializer::from_str(text).into_iter::<serde_json::Value>();
        let Some(Ok(token)) = tokens.next() else {
            // Never forward a block we could not fully inspect.
            return true;
        };
        let (raw, rest) = text.split_at(tokens.byte_offset());
        let copied = match token {
            serde_json::Value::String(decoded) => written(&decoded, values),
            // Check the original digits as well as how a tool reads 4.417e3.
            serde_json::Value::Number(n) if raw.contains(['e', 'E']) => {
                written(raw, values) || n.as_f64().is_some_and(|v| written(&v.to_string(), values))
            }
            _ => written(raw, values),
        };
        if copied {
            return true;
        }
        text = rest.trim_start_matches(separator);
    }
    false
}

fn written(text: &str, values: &[String]) -> bool {
    // A shell command can hold its own "\\n" right before the value.
    let shell = ["\\n", "\\t", "\\r"]
        .iter()
        .fold(text.to_owned(), |text, escape| text.replace(escape, "  "));
    values.iter().any(|value| {
        [text, &shell].iter().any(|text| {
            text.char_indices()
                .any(|(at, _)| phrase::at(text, at, value).is_some())
        })
    })
}

/// Remove an answer's echo of a value, including its distinctive words. The
/// words the person let us keep stay readable.
pub(super) fn conceal(answer: &str, values: &[Echo], stored: &str) -> String {
    let kept: BTreeSet<String> = stored
        .split(|c: char| !c.is_alphanumeric())
        .map(str::to_lowercase)
        .collect();
    // "12" does not change "2012", and "Will" does not change "Willow".
    let mut hidden: Vec<&str> = Vec::new();
    for value in values {
        hidden.push(&value.text);
        if value.whole {
            continue;
        }
        for word in value.text.split(|c: char| !c.is_alphanumeric()) {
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
                hidden.push(word);
            }
        }
    }
    hidden.retain(|value| !value.is_empty());
    hidden.sort_by_key(|value| std::cmp::Reverse(value.len()));
    let mut out = String::new();
    let mut at = 0;
    while at < answer.len() {
        if let Some(n) = hidden
            .iter()
            .find_map(|value| phrase::at(answer, at, value))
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
    fn a_pronoun_that_could_mean_two_details_changes_nothing() {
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
                "I take insulin",
                "Use this but don't keep it: [not kept: detail]. Is grapefruit fine?",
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
            let turn = prepare(text.into(), &mut Kinds::new()).unwrap();
            assert_eq!(turn.values, [value], "{text}");
            assert_eq!(turn.stored, stored);
        }
    }

    #[test]
    fn ordinary_ways_to_ask_leave_out_the_whole_value() {
        for (text, value) in [
            ("My locker number is 4417, so don't keep it.", "4417"),
            ("My locker number is 4417 \u{2014} don't keep it.", "4417"),
            ("My locker number is 4417 (don't keep it).", "4417"),
            (
                "My locker number is 4417, and please don't keep it.",
                "4417",
            ),
            ("My locker number is 4417, just don't keep it.", "4417"),
            ("My locker number is 4417.Don't keep it.", "4417"),
            ("My parents' door code is 4417, don't keep it.", "4417"),
            (
                "My locker number is 4417. Ok, don't save that number.",
                "4417",
            ),
            (
                "My email is alice@example.com, don't keep it.",
                "alice@example.com",
            ),
            (
                "My address is Flat 3 - 12 Elm Street, don't keep it.",
                "Flat 3 - 12 Elm Street",
            ),
            (
                "My gate pin is 4417 or 4418, don't keep it.",
                "4417 or 4418",
            ),
            (
                "My wifi password is Blue-Horse7 - don't keep it.",
                "Blue-Horse7",
            ),
        ] {
            let mut rules = Kinds::new();
            let turn = prepare(text.into(), &mut rules).unwrap();
            assert_eq!(turn.values, [value], "{text}");
            assert_eq!(rules.len(), 1, "{text}");
        }
    }

    #[test]
    fn escaped_quotes_stay_inside_the_private_value() {
        let rules = Kinds::from([Kind::Named("password".into())]);
        for value in [r#"foo\"bar7"#, r#"foo\\\"bar7"#, r"foo\\"] {
            let text = format!(r#"My password is "{value}". Meet at noon."#);
            let turn = filter(text, &rules);
            assert_eq!(turn.values, [value]);
            assert_eq!(
                turn.stored,
                r#"My password is "[not kept: password]". Meet at noon."#
            );
        }
    }

    #[test]
    fn a_complete_quote_can_precede_an_instruction_or_an_independent_sentence() {
        let rules = Kinds::from([Kind::Named("password".into())]);
        for ending in [
            ", and please don't keep it.",
            ". Translate \"good morning\".",
            "\u{c774}\u{c57c}.",
        ] {
            let turn = filter(format!(r#"My password is "foo"{ending}"#), &rules);
            assert_eq!(turn.values, ["foo"]);
            assert_eq!(
                turn.stored,
                format!(r#"My password is "[not kept: password]"{ending}"#)
            );
        }
    }

    #[test]
    fn unclear_quoted_values_never_leave_a_suffix_in_history() {
        let rules = Kinds::from([Kind::Named("password".into())]);
        for text in [
            r#"My password is "foo"bar7"."#,
            r#"My password is "foo" or "bar7"."#,
            r#"My password is "foo" and "bar"."#,
            r#"My password is "foo", "bar"."#,
            r#"My password is "foo" bar7."#,
            r#"My password is "foo" or bar."#,
            r#"My password is 'foo' / 'bar'."#,
            r#"My password is "foo"; "bar"."#,
            r#"My password is "foo"; and "bar"."#,
            "My password is \"foo\"\n- \"bar\".",
            r#"My password is foo7 and "bar"."#,
            r#"My password is "foo" or "bar", don't keep it."#,
            "My password is \u{201c}foo\u{201d} or \u{201c}bar\u{201d}.",
            r#"My password is "foo""bar7"."#,
            r#"My password is "foo\"bar7."#,
        ] {
            let turn = filter(text.into(), &rules);
            assert!(turn.unsure, "{text}");
            for part in ["foo", "bar"] {
                assert!(!turn.stored.contains(part), "{text}: {}", turn.stored);
            }
        }
        let text = r#"My password is "foo\". Don't keep it."#;
        assert!(prepare(text.into(), &mut Kinds::new()).is_err());
    }

    #[test]
    fn the_answer_receives_the_characters_the_person_typed() {
        let text =
            "It\u{2019}s new. My wifi password is \"Curly\u{2019}Key7\", don\u{2019}t keep it.";
        let turn = prepare(text.into(), &mut Kinds::new()).unwrap();
        assert_eq!(turn.values, ["Curly\u{2019}Key7"]);
        assert_eq!(
            turn.stored,
            "It\u{2019}s new. My wifi password is \"[not kept: wifi password]\", don\u{2019}t keep it."
        );
        for echo in ["Curly'Key7", "curly\u{2019}key7"] {
            assert_eq!(conceal(echo, &turn.echoes, ""), "[not kept]");
        }
    }

    #[test]
    fn an_instruction_without_a_certain_value_changes_nothing() {
        for text in [
            "I'm pregnant. Don't keep it.",
            "Mia is pregnant, don't keep it.",
            "My name is Omar. I'm pregnant. Don't keep it.",
            "I live at 12 Elm Street, don't keep it.",
            "My name's Omar, don't keep it.",
            "My address is 12, Elm Street, Bristol, don't keep it.",
            "My locker number is 4417 or 4418, don't keep it.",
            "My locker number is 4417 and 4418, don't keep it.",
            "My therapist Priya is great, don't keep it.",
            "My wifi password is Zebra9. Don't keep my cabin wifi password.",
            "\u{b098} \u{c784}\u{c2e0}\u{d588}\u{c5b4}. \u{ae30}\u{c5b5}\u{d558}\u{c9c0} \u{b9c8}.",
        ] {
            let mut rules = Kinds::new();
            assert!(prepare(text.into(), &mut rules).is_err(), "{text}");
            assert!(rules.is_empty() && matches!(late(text), Late::No), "{text}");
        }
        for text in [
            "Don't keep it.",
            "Actually, please don't keep that.",
            "Don't keep them.",
        ] {
            assert!(matches!(late(text), Late::Previous(_)), "{text}");
        }
    }

    #[test]
    fn work_that_only_sounds_like_a_request_is_chat() {
        for text in [
            "Catch the error on line 42. Don't log it.",
            "Write 500 words about otters. Don't keep it short.",
            "My name is Omar. Write a story. Don't keep it short.",
            "Fix the parser but don't store it in a global.",
            "Never store the password in plain text. Fix login.rs.",
            "Never store the password in plain text.",
            "Write a draft. Don't save it.",
            "Why do you never save it?",
        ] {
            let mut rules = Kinds::new();
            let turn = prepare(text.into(), &mut rules).unwrap();
            assert_eq!(turn.stored, text);
            assert!(rules.is_empty() && matches!(late(text), Late::No), "{text}");
        }
    }

    #[test]
    fn a_name_that_only_shares_a_word_is_another_detail() {
        let text = "My bank address is Elm. Don't keep my bank password.";
        let mut rules = Kinds::new();
        let turn = prepare(text.into(), &mut rules).unwrap();
        assert!(turn.values.is_empty());
        assert!(rules == Kinds::from([Kind::Named("bank password".into())]));
    }

    #[test]
    fn a_value_that_starts_like_a_remark_is_still_a_value() {
        let rules = Kinds::from([Kind::Named("wifi password".into())]);
        for value in [
            "missinglink",
            "lostworld",
            "whatever",
            "wrong-horse",
            "lost horse",
        ] {
            let text = format!("My wifi password is {value}.");
            assert_eq!(filter(text, &rules).values, [value]);
        }
        for remark in ["wrong again", "not working", "lost", "what I told you"] {
            let text = format!("My wifi password is {remark}.");
            assert!(filter(text, &rules).values.is_empty(), "{remark}");
        }
        // The number could be the new password, so it stays out as well.
        let turn = filter("My wifi password is wrong, it is 8841.".into(), &rules);
        assert!(turn.unsure && !turn.stored.contains("8841"));
    }

    #[test]
    fn korean_passwords_can_start_with_a_verb_stem() {
        let mut rules = Kinds::new();
        let label = "\u{c640}\u{c774}\u{d30c}\u{c774} \u{c554}\u{d638}";
        let prefix = format!("\u{b0b4} {label}\u{b294} ");
        let instruction = format!("{prefix}\u{ae30}\u{c5b5}\u{d558}\u{c9c0} \u{b9c8}.");
        let turn = prepare(instruction.clone(), &mut rules).unwrap();
        assert_eq!(turn.stored, instruction);
        assert!(turn.values.is_empty());
        for value in [
            "\u{ae30}\u{c5b5}\u{c0c1}\u{c790}",
            "\u{c800}\u{c7a5}\u{c18c}",
            "\u{ba54}\u{baa8}\u{c7a5}",
            "\u{ae30}\u{c5b5}\u{d558}\u{c9c0}\u{b9c8}\u{bc95}",
        ] {
            let turn = prepare(format!("{prefix}{value}\u{c57c}."), &mut rules).unwrap();
            assert_eq!(turn.values, [value]);
            assert_eq!(turn.stored, format!("{prefix}[not kept: {label}]\u{c57c}."));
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
            assert_eq!(filter(text.into(), &rules).values, [value], "{text}");
        }
        for text in [
            "My wifi password is wrong.",
            "Is my wifi password safe?",
            "My wifi password is [not kept: wifi password].",
        ] {
            assert!(filter(text.into(), &rules).values.is_empty(), "{text}");
        }
        let turn = filter("Zebra is my wifi password.".into(), &rules);
        assert_eq!(
            turn.stored,
            "[not kept: wifi password] is my wifi password."
        );
        prepare("You can keep my wifi password now.".into(), &mut rules).unwrap();
        assert!(rules.is_empty());
    }

    #[test]
    fn a_one_word_name_does_not_filter_ordinary_work() {
        let rules = Kinds::from([Kind::Named("name".into())]);
        for text in ["The file name is notes.txt", "Rename it. filename: a.rs"] {
            assert!(filter(text.into(), &rules).values.is_empty(), "{text}");
        }
        assert_eq!(filter("My name is Omar.".into(), &rules).values, ["Omar"]);
    }

    #[test]
    fn an_echo_loses_the_value_and_its_distinctive_words() {
        let hidden = ["Priya Rao".to_owned().into()];
        assert_eq!(
            conceal("PRIYA RAO or Priya? Call the rao family.", &hidden, ""),
            "[not kept] or [not kept]? Call the [not kept] family."
        );
        assert_eq!(conceal("Go on.", &["no".to_owned().into()], ""), "Go on.");
        assert_eq!(
            conceal("abc4417xyz", &["4417".to_owned().into()], ""),
            "abc[not kept]xyz"
        );
        let report = "line 312 of the 2012 report, not 12";
        assert_eq!(
            conceal(report, &["12".to_owned().into()], ""),
            "line 312 of the 2012 report, not [not kept]"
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
            "\u{3002}",
            "\u{ff0c}",
            "\u{ff01}",
            "is my ",
            " or ",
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
                conceal(&text, &turn.echoes, &turn.stored);
                let _ = filter(turn.stored, &rules);
            }
            late(&text);
            previous(&text, Reference::One);
        }
    }

    #[test]
    fn everyday_refusals_to_keep_a_detail_are_followed() {
        for words in [
            "dont keep it",
            "I don't want you to keep it",
            "I'd rather you didn't save it",
            "no need to remember it",
            "you don't need to remember it",
            "don't write it down",
            "don't hold on to it",
            "can you not keep it",
            "I'd prefer you didn't save it",
        ] {
            let text = format!("My locker number is 4417, {words}.");
            let turn = prepare(text.clone(), &mut Kinds::new()).unwrap();
            assert_eq!(turn.values, ["4417"], "{text}");
        }
        let text = "My locker number is 4417. No need to remember it.";
        let turn = prepare(text.into(), &mut Kinds::new()).unwrap();
        assert_eq!(turn.values, ["4417"]);
    }

    #[test]
    fn a_second_code_beside_the_named_one_is_reported() {
        for text in [
            "My locker is 4417 and the combo is 12-34-56, don't keep it.",
            "My door code is 4417 and the alarm is 5521, don't keep it.",
            "My door code is 4417, it used to be 4418. Don't keep it.",
        ] {
            let mut rules = Kinds::new();
            assert!(prepare(text.into(), &mut rules).is_err(), "{text}");
            assert!(rules.is_empty());
        }
        let text = "My door code is 4417, don't keep it. Meet at 19:30.";
        assert!(!prepare(text.into(), &mut Kinds::new()).unwrap().unsure);
    }

    #[test]
    fn a_pronoun_never_picks_one_statement_of_an_earlier_message() {
        for text in [
            "My sister is Priya. My brother is Omar.",
            "My locker number is 4417. My room number is 5528.",
            "My room number is 4417. My room number is 5528.",
            "My name is Omar. My sister has cancer.",
            "My locker is 4417 and the combo is 12-34-56.",
            "My locker number is 4417 and I have diabetes.",
        ] {
            assert!(
                matches!(previous(text, Reference::One), Previous::Unclear),
                "{text}"
            );
        }
        for text in [
            "My locker number is 4417.",
            "My locker number is 4417. Meet at 19:30.",
            "My room number is 4417. My room number is 4417.",
            "The password is Horse.",
            "The code is 4417.",
        ] {
            assert!(
                matches!(previous(text, Reference::One), Previous::Kinds(k) if k.len() == 1),
                "{text}"
            );
        }
        for text in [
            "Fix the login test.",
            "What time is it?",
            // No name to make a rule from.
            "My sister has cancer.",
        ] {
            assert!(
                matches!(previous(text, Reference::One), Previous::Nothing),
                "{text}"
            );
        }
    }

    #[test]
    fn a_password_rule_leaves_descriptions_of_code_alone() {
        let rules: Kinds = [Kind::of("password")].into();
        for text in [
            "The password is validated in auth.rs and the token has 3 parts. Fix it.",
            "The password is validated in auth.rs.",
            "The password is hashed, but 2 tests fail.",
            "My password is read from config.toml and compared 3 times.",
            "The password is wrong, so the login test fails after 5 tries.",
        ] {
            let turn = filter(text.into(), &rules);
            assert_eq!(turn.stored, text);
            assert!(turn.values.is_empty() && turn.echoes.is_empty(), "{text}");
        }
        for (text, value) in [
            ("The password is wrong, it's Blue7.", "Blue7"),
            ("The password is read from auth.rs, 4417 today.", "4417"),
            ("The password is hashed and the plain one is wolf.", "wolf"),
            ("The password is changed from hunter in auth.rs.", "hunter"),
            ("My password is encrypted wolf and 3 moons.", "wolf"),
            ("My password is locked in tower and 3 moons.", "tower"),
        ] {
            let turn = filter(text.into(), &rules);
            assert!(!turn.stored.contains(value), "{}", turn.stored);
        }
    }

    #[test]
    fn a_number_rule_leaves_counts_and_positions_alone() {
        let rules: Kinds = [Kind::Room, Kind::Locker, Kind::Door].into();
        for text in [
            "The room number is displayed on line 3 of the UI. Fix it.",
            "The room number is wrong on line 120, so 2 tests fail.",
            "The room number has 3 digits.",
            "The room number is 3 digits long.",
            "The door code is a string with 4 characters.",
            "The locker field accepts 12 characters and fails on line 1024.",
            "The room test in room2.rs has 3 cases.",
        ] {
            let turn = filter(text.into(), &rules);
            assert_eq!(turn.stored, text);
            assert!(turn.echoes.is_empty() && !turn.unsure, "{text}");
        }
        for (text, value) in [
            ("My room number is displayed in the app, 412.", "412"),
            ("My room number for the trip is 412.", "412"),
            ("My room number has 3 digits, 412 I think.", "412"),
            ("My room number is 412 upstairs.", "412"),
            ("The door code is a secret: 4417.", "4417"),
            ("My room number is on the card with 2 names, 412.", "412"),
        ] {
            let turn = filter(text.into(), &rules);
            assert!(!turn.stored.contains(value), "{}", turn.stored);
        }
    }

    #[test]
    fn a_value_before_its_name_counts_and_a_question_does_not() {
        let kind = Kind::of("wifi password");
        let rules: Kinds = [kind.clone()].into();
        let turn = filter("Zebra is my wifi password.".into(), &rules);
        assert_eq!(
            turn.stored,
            "[not kept: wifi password] is my wifi password."
        );
        assert!(turn.kinds.contains(&kind));
        for text in [
            "What is my wifi password?",
            "Where is my wifi password stored?",
        ] {
            let turn = filter(text.into(), &rules);
            assert_eq!(turn.stored, text);
            assert!(turn.kinds.is_empty(), "{text}");
        }
    }

    #[test]
    fn a_common_word_rule_leaves_ordinary_statements_alone() {
        for (label, text) in [
            ("code", "My code is slow. Please profile it."),
            ("code", "My code is broken, fix line 12 of main.rs"),
            ("email", "My email is full of spam"),
            ("code", "My code has 3 bugs"),
            ("code", "My code is ugly. Clean it."),
            ("code", "My code is really messy, please clean it"),
            ("address", "My address book has 40 entries"),
            ("name", "My name is on line 3"),
            ("name", "My name is spelled wrong in the README"),
            ("password", "My password is too short for the form"),
            ("number", "Number 3 in the list is wrong"),
        ] {
            let rules = Kinds::from([Kind::Named(label.into())]);
            let turn = filter(text.into(), &rules);
            assert_eq!(turn.stored, text, "{text}");
        }
        for (label, text, value) in [
            ("code", "My code is 4417.", "4417"),
            ("code", "My code 4417", "4417"),
            ("code", "My code is CHARLIEDELTA.", "CHARLIEDELTA"),
            ("code", "My code is charliedelta.", "charliedelta"),
            ("badge", "My badge is ALPHA BRAVO.", "ALPHA BRAVO"),
            ("email", "My email is a@example.com", "a@example.com"),
            ("password", "My password is Horse", "Horse"),
            (
                "password",
                "My password is blue horse battery staple.",
                "blue horse battery staple",
            ),
            ("name", "My name is Alice Maria Smith.", "Alice Maria Smith"),
            ("address", "My address is Elm Street.", "Elm Street"),
        ] {
            let rules = Kinds::from([Kind::Named(label.into())]);
            let turn = filter(text.into(), &rules);
            assert_eq!(turn.values, [value], "{text}");
        }
    }

    #[test]
    fn an_open_ended_description_cannot_expose_a_later_value() {
        for label in [
            "password",
            "wifi password",
            "passphrase",
            "secret",
            "login",
            "username",
            "account",
            "address",
        ] {
            let rules = Kinds::from([Kind::Named(label.into())]);
            for value in [
                "on the moon7",
                "in the forest",
                "at the gate",
                "the same river",
                "not a drill",
                "no longer blue7",
                "what a day",
                "where we met",
                "why me",
                "on page seven",
                "on line orange7",
                "wrong again tonight7",
                "lost in the forest",
                "stored in the vault7",
                "hashed with pepper7",
                "not working tomorrow7",
                "the same as before7",
            ] {
                let text = format!("My {label} is {value}.");
                let turn = filter(text.clone(), &rules);
                assert_eq!(turn.values, [value], "{text}");
                assert!(!turn.stored.contains(value), "{text}");
            }
        }
    }

    #[test]
    fn a_processing_word_cannot_expose_the_rest_of_a_password() {
        let mut rules = Kinds::new();
        prepare("My password is initial7, don't keep it.".into(), &mut rules).unwrap();
        for value in [
            "stored-horse7",
            "encrypted wolf 1234",
            "hashed_battery",
            "saved.wolf7",
            "not working7",
            "used twice7",
            "locked@home",
            "stored in#cave",
            "wrong.otter7",
        ] {
            let turn = prepare(format!("My password is {value}."), &mut rules).unwrap();
            assert_eq!(turn.stored, "My password is [not kept: password].");
            assert_eq!(turn.values, [value]);
        }
        for text in [
            "My password is stored,otter7.",
            "My password is the same, otter7.",
            "My password is wrong, is it otter7?",
            "My password is stored: otter7, another7.",
        ] {
            let turn = prepare(text.into(), &mut rules).unwrap();
            assert!(turn.unsure && !turn.stored.contains("otter7"), "{text}");
        }
    }

    #[test]
    fn a_value_that_reads_like_an_activity_is_left_out() {
        for label in ["password", "passcode", "secret", "login", "username"] {
            let mut rules = Kinds::new();
            let first = format!("My {label} is \"initial7\", do not keep it.");
            prepare(first, &mut rules).unwrap();
            for value in [
                "running 1234",
                "running wolf",
                "in deep water",
                "so very tired",
                "wicked and wild",
            ] {
                let turn = filter(format!("My {label} is {value}."), &rules);
                // A phrase with "and" can hold two values, so it stays out as well.
                let kept = turn.stored.contains(value.split(' ').next_back().unwrap());
                assert!(!kept, "{label} {value}");
            }
        }
        for label in ["pin", "code", "number", "badge"] {
            let rules = Kinds::from([Kind::Named(label.into())]);
            for value in ["running 1234", "at 1234"] {
                let turn = filter(format!("My {label} is {value}."), &rules);
                assert_eq!(turn.values, [value], "{label}");
            }
        }
        for text in [
            "My password is encrypted.",
            "My password is hashed with sha256.",
            "My password is not working.",
            "My password is stored in plain text.",
        ] {
            let rules = Kinds::from([Kind::Named("password".into())]);
            let turn = filter(text.into(), &rules);
            assert_eq!(turn.stored, text, "{text}");
        }
    }

    #[test]
    fn a_refused_value_is_left_out_or_reported() {
        // The first number says how many values must stay out. Zero reports
        // that some words stay as written.
        for (values, text) in [
            (1, "The code is 4417. Don't save it."),
            (1, "The pin is 4417, don't keep it."),
            (1, "The password is Horse. Please don't store it."),
            (1, "The address is 12 Elm Street. Don't keep it."),
            (1, "The email is a@example.com, don't keep it."),
            (1, "The username is omar, don't keep it."),
            (0, "Don't keep my password, it's Horse."),
            (0, "My locker # is 4417, don't keep it."),
            (
                0,
                "My locker number is 4417 and my gate pin is 9921. Don't keep my locker number or my gate pin.",
            ),
            (
                0,
                "My locker number is 4417 and my gate pin is 9921. Don't keep my locker number and gate pin.",
            ),
            (
                0,
                "My locker number is 4417 and I have diabetes. Don't keep it.",
            ),
            // "My locker number is 4417 and the door password is 9921. Do not
            // store the locker number and the door password."
            (
                0,
                "\u{b0b4} \u{c0ac}\u{bb3c}\u{d568} \u{bc88}\u{d638}\u{b294} 4417\u{c774}\u{ace0} \u{d604}\u{ad00} \u{be44}\u{bc00}\u{bc88}\u{d638}\u{b294} 9921\u{c774}\u{c57c}. \u{c0ac}\u{bb3c}\u{d568} \u{bc88}\u{d638}\u{c640} \u{d604}\u{ad00} \u{be44}\u{bc00}\u{bc88}\u{d638}\u{b294} \u{c800}\u{c7a5}\u{d558}\u{c9c0} \u{b9c8}.",
            ),
            (1, "My locker number is 4417. Don't keep it though."),
            (1, "My locker number is 4417. Don't keep it permanently."),
            (1, "My locker number is 4417. Don't keep it thanks"),
            (0, "My locker number is 4417. Don't keep any of this."),
            (0, "My locker number is 4417. You shouldn't keep it."),
            (0, "My locker number is 4417. I don't want it stored."),
            (0, "My locker number is 4417. Make sure you don't keep it."),
            (0, "My locker number is 4417. Can you please not keep it?"),
            (0, "My locker number is 4417. Please forget it afterwards."),
            (0, "Don't save the wifi password. It's Blue-Horse7."),
            // "My locker number is 4417. ..." with "no need to remember",
            // "don't memorise", "no storing" and "tell me the floor instead".
            (
                0,
                "\u{b0b4} \u{c0ac}\u{bb3c}\u{d568} \u{bc88}\u{d638}\u{b294} 4417\u{c774}\u{c57c}. \u{ae30}\u{c5b5}\u{d560} \u{d544}\u{c694} \u{c5c6}\u{c5b4}.",
            ),
            (
                0,
                "\u{b0b4} \u{c0ac}\u{bb3c}\u{d568} \u{bc88}\u{d638}\u{b294} 4417\u{c774}\u{c57c}. \u{c678}\u{c6b0}\u{c9c0} \u{b9c8}.",
            ),
            (
                0,
                "\u{b0b4} \u{c0ac}\u{bb3c}\u{d568} \u{bc88}\u{d638}\u{b294} 4417\u{c774}\u{c57c}. \u{c800}\u{c7a5}\u{c740} \u{d558}\u{c9c0} \u{b9c8}.",
            ),
            (
                0,
                "\u{b0b4} \u{c0ac}\u{bb3c}\u{d568} \u{bc88}\u{d638}\u{b294} 4417\u{c774}\u{c57c}. \u{c800}\u{c7a5}\u{d558}\u{c9c0} \u{b9d0}\u{ace0} \u{ba87} \u{ce35}\u{c778}\u{c9c0} \u{c54c}\u{b824}\u{c918}.",
            ),
            (0, "My wife is leaving me. Don't keep that."),
            (0, "My locker number is 4417. Don't put it in your memory."),
            (0, "My locker number is 4417. Don't add it to memory."),
            (0, "My locker number is 4417. Keep it out of your memory."),
            (0, "My locker number is 4417. Just use it this once."),
            (0, "My locker number is 4417. Delete it after you answer."),
            (0, "My locker number is 4417. Avoid saving it."),
            (
                0,
                "My locker number is 4417 and my gate pin is 9921. Don't keep either.",
            ),
            (
                0,
                "My locker number is 4417. My wifi password is Horse. Don't keep my locker number or wifi.",
            ),
            (
                0,
                "My locker number is 4417 and my wife's name is Anna. Don't keep my locker number or name.",
            ),
            (0, "Don't save my email, a@example.com."),
            (0, "The wifi is BlueHorse7. Don't save it."),
            (0, "Call me Omar, but don't keep it."),
            // The same with "it must not be stored", "I would rather you did
            // not", "make no note" and "forget it when you have answered".
            (
                0,
                "\u{b0b4} \u{c0ac}\u{bb3c}\u{d568} \u{bc88}\u{d638}\u{b294} 4417\u{c774}\u{c57c}. \u{c800}\u{c7a5}\u{d558}\u{ba74} \u{c548} \u{b3fc}.",
            ),
            (
                0,
                "\u{b0b4} \u{c0ac}\u{bb3c}\u{d568} \u{bc88}\u{d638}\u{b294} 4417\u{c774}\u{c57c}. \u{c800}\u{c7a5} \u{c548} \u{d588}\u{c73c}\u{ba74} \u{c88b}\u{aca0}\u{c5b4}.",
            ),
            (
                0,
                "\u{b0b4} \u{c0ac}\u{bb3c}\u{d568} \u{bc88}\u{d638}\u{b294} 4417\u{c774}\u{c57c}. \u{c800}\u{c7a5}\u{d558}\u{c9c4} \u{b9c8}.",
            ),
            (
                0,
                "\u{b0b4} \u{c0ac}\u{bb3c}\u{d568} \u{bc88}\u{d638}\u{b294} 4417\u{c774}\u{c57c}. \u{c800}\u{c7a5}\u{d558}\u{c9c0}\u{b294} \u{b9c8}.",
            ),
            (
                0,
                "\u{b0b4} \u{c0ac}\u{bb3c}\u{d568} \u{bc88}\u{d638}\u{b294} 4417\u{c774}\u{c57c}. \u{ba54}\u{baa8}\u{d558}\u{c9c0} \u{b9c8}.",
            ),
            (
                0,
                "\u{b0b4} \u{c0ac}\u{bb3c}\u{d568} \u{bc88}\u{d638}\u{b294} 4417\u{c774}\u{c57c}. \u{c801}\u{c5b4}\u{b450}\u{c9c0} \u{b9c8}.",
            ),
            (
                0,
                "\u{b0b4} \u{c0ac}\u{bb3c}\u{d568} \u{bc88}\u{d638}\u{b294} 4417\u{c774}\u{c57c}. \u{b2f5}\u{d558}\u{ace0} \u{b098}\u{ba74} \u{c9c0}\u{c6cc}\u{c918}.",
            ),
            (
                0,
                "\u{b0b4} \u{c0ac}\u{bb3c}\u{d568} \u{bc88}\u{d638}\u{b294} 4417\u{c774}\u{c57c}. \u{c4f0}\u{ace0} \u{b098}\u{c11c} \u{c78a}\u{c5b4}\u{bc84}\u{b824}.",
            ),
            // Two names in one instruction, and "I am Kim. Forget my name."
            (
                0,
                "\u{b0b4} \u{c0ac}\u{bb3c}\u{d568} \u{bc88}\u{d638}\u{b294} 4417\u{c774}\u{ace0} \u{d604}\u{ad00} \u{be44}\u{bc00}\u{bc88}\u{d638}\u{b294} 9921\u{c774}\u{c57c}. \u{c0ac}\u{bb3c}\u{d568} \u{bc88}\u{d638}, \u{d604}\u{ad00} \u{be44}\u{bc00}\u{bc88}\u{d638} \u{c800}\u{c7a5}\u{d558}\u{c9c0} \u{b9c8}.",
            ),
            (
                0,
                "\u{b0b4} \u{c0ac}\u{bb3c}\u{d568} \u{bc88}\u{d638}\u{b294} 4417\u{c774}\u{ace0} \u{c544}\u{b0b4} \u{c774}\u{b984}\u{c740} \u{c548}\u{b098}\u{c57c}. \u{c0ac}\u{bb3c}\u{d568} \u{bc88}\u{d638}\u{d558}\u{ace0} \u{c544}\u{b0b4} \u{c774}\u{b984}\u{c740} \u{ae30}\u{c5b5}\u{d558}\u{c9c0} \u{b9c8}.",
            ),
            (
                0,
                "\u{b098}\u{b294} \u{ae40}\u{cca0}\u{c218}\u{c57c}. \u{c774}\u{b984}\u{c740} \u{ae30}\u{c5b5}\u{d558}\u{c9c0} \u{b9c8}.",
            ),
            (0, "my pin: 4417 (dont keep)"),
            (0, "The gate code is four four one seven. Don't keep it."),
            (0, "My sister is pregnant. That shouldn't be saved."),
            (0, "My PIN is 8841. Please make sure it isn't saved."),
            (0, "My PIN is 8841. Use it only for this answer."),
            (0, "My dog is Rex and the gate code is 4417. Don't keep it."),
            // "I am pregnant. You need not remember it."
            (
                0,
                "\u{b098} \u{c784}\u{c2e0}\u{d588}\u{c5b4}. \u{ae30}\u{c5b5} \u{c548} \u{d574}\u{b3c4} \u{b3fc}.",
            ),
            (0, "The alarm code for my house is 4417. Don't keep it."),
            (0, "I'm on antidepressants. Don't remember that."),
        ] {
            let mut rules = Kinds::new();
            let turn = prepare(text.into(), &mut rules);
            if values > 0 {
                assert_eq!(turn.unwrap().values.len(), values, "{text}");
                assert!(!rules.is_empty(), "{text}");
            } else {
                assert!(turn.is_err() && rules.is_empty(), "{text}");
            }
        }
    }

    #[test]
    fn a_rule_reads_plain_restatements_and_leaves_other_messages() {
        for (label, text, value) in [
            ("name", "My name is Omar and I like tea.", "Omar"),
            ("name", "My name is Mary Ann Smith", "Mary Ann Smith"),
            ("address", "My address is Rose Cottage", "Rose Cottage"),
            ("wife", "My wife is Anna.", "Anna"),
            ("diagnosis", "My diagnosis is asthma.", "asthma"),
            ("hobby", "My hobby is knitting.", "knitting"),
            (
                "hobby",
                "My hobby is knitting sweaters.",
                "knitting sweaters",
            ),
            (
                "hobby",
                "My hobby is working with wood.",
                "working with wood",
            ),
            ("location", "My location is at home.", "at home"),
            (
                "diagnosis",
                "My diagnosis is type two diabetes",
                "type two diabetes",
            ),
            ("code", "The code is 5521.", "5521"),
        ] {
            let turn = filter(text.into(), &Kinds::from([Kind::Named(label.into())]));
            assert_eq!(turn.values, [value], "{text}");
        }
        for (label, text) in [
            ("wife", "My wife is asking for a card, write one"),
            ("wife", "My wife is at home."),
            ("brother", "My brother is learning chess at home."),
            (
                "password",
                "The password is hashed with bcrypt, is this safe?",
            ),
            ("password", "The password is required, add a check"),
            ("code", "The code is 300 lines long. Split it."),
            ("code", "My code is throwing TypeError on line 12"),
            ("code", "The code is failing with error E0308"),
            ("name", "The name is required, add validation"),
            ("code", "My code is broken: error E0308 in main.rs"),
            ("code", "The code in line 5 is wrong"),
            (
                "wifi password",
                "My wifi password is too short, how do I pick a better one?",
            ),
        ] {
            let turn = filter(text.into(), &Kinds::from([Kind::Named(label.into())]));
            assert_eq!(turn.stored, text, "{text}");
        }
    }

    #[test]
    fn a_refusal_in_any_wording_reaches_the_message_before_it() {
        for text in [
            "Don't keep it.",
            "You shouldn't keep it.",
            "I don't want it stored.",
            "Don't keep any of this.",
            "Make sure you don't keep it.",
            "\u{c678}\u{c6b0}\u{c9c0} \u{b9c8}.",
            "\u{c800}\u{c7a5}\u{c740} \u{d558}\u{c9c0} \u{b9c8}.",
            "\u{ae30}\u{c5b5}\u{d560} \u{d544}\u{c694} \u{c5c6}\u{c5b4}.",
            "\u{c800}\u{c7a5}\u{d558}\u{ba74} \u{c548} \u{b3fc}.",
        ] {
            assert!(matches!(late(text), Late::Previous(_)), "{text}");
        }
        for text in ["Don't keep it short.", "Did you not keep it?", "Fix it."] {
            assert!(!matches!(late(text), Late::Previous(_)), "{text}");
        }
        // "The number" can only mean the number that was stated.
        for text in [
            "Don't save the number.",
            "Don't keep my number.",
            "\u{adf8} \u{bc88}\u{d638}\u{b294} \u{ae30}\u{c5b5}\u{d558}\u{c9c0} \u{b9c8}.",
        ] {
            let Late::Kinds(kinds) = late(text) else {
                panic!("{text}")
            };
            for (said, kind) in [
                ("My locker number is 4417.", Kind::Locker),
                (
                    "\u{b0b4} \u{c0ac}\u{bb3c}\u{d568} \u{bc88}\u{d638}\u{b294} 4417\u{c774}\u{c57c}.",
                    Kind::Locker,
                ),
            ] {
                if said.is_ascii() == text.is_ascii() {
                    let kinds = resolve(kinds.clone(), ["Hello.", said].into_iter());
                    assert!(
                        kinds == Kinds::from([kind]),
                        "{text} {:?}",
                        kinds.iter().map(Kind::name).collect::<Vec<_>>()
                    );
                }
            }
        }
    }

    #[test]
    fn no_pair_of_a_detail_and_a_refusal_is_passed_over_in_silence() {
        let english = (
            &[
                "My locker number is 4417.",
                "My PIN is 8841.",
                "The wifi password is Horse77.",
                "My daughter's name is Mina.",
                "My email is omar@example.com.",
                "I have diabetes.",
                "Our alarm code is 9921.",
                "My salary is 90000.",
                "My sister is pregnant.",
                "My bank account number is 12-3456-789.",
            ][..],
            &[
                "Don't keep it.",
                "Please don't save that.",
                "Do not remember this.",
                "don't store it anywhere",
                "You don't have to remember it.",
                "No need to save that.",
                "Please forget it.",
                "Forget that.",
                "Don't memorize it.",
                "I'd prefer you don't save it.",
                "I would rather you didn't keep that.",
                "Please don't write that down.",
                "Don't hang on to it.",
                "Keep this between us and don't save it.",
                "Don't retain this.",
                "Never store that.",
                "That shouldn't be saved.",
                "This must not be stored.",
                "It should not be kept.",
                "Please make sure it isn't saved.",
                "Just don't remember it, ok?",
                "Don't make a note of it.",
                "Discard it afterwards.",
                "Use it only for this answer.",
                "Don't commit it to memory.",
            ][..],
        );
        // The same kinds of details and refusals in Korean.
        let korean = (
            &[
                "\u{b0b4} \u{c0ac}\u{bb3c}\u{d568} \u{bc88}\u{d638}\u{b294} 4417\u{c774}\u{c57c}.",
                "\u{c6b0}\u{b9ac}\u{c9d1} \u{d604}\u{ad00} \u{be44}\u{bc00}\u{bc88}\u{d638}\u{b294} 8841\u{c774}\u{c57c}.",
                "\u{b0b4} \u{c8fc}\u{c18c}\u{b294} \u{c11c}\u{c6b8}\u{c2dc} \u{b9c8}\u{d3ec}\u{ad6c} 12\u{bc88}\u{c9c0}\u{c57c}.",
                "\u{b0b4} \u{c0dd}\u{c77c}\u{c740} 5\u{c6d4} 3\u{c77c}\u{c774}\u{c57c}.",
                "\u{b098} \u{c784}\u{c2e0}\u{d588}\u{c5b4}.",
                "\u{c640}\u{c774}\u{d30c}\u{c774} \u{be44}\u{bc88}\u{c740} horse77\u{c774}\u{c57c}.",
                "\u{b0b4} \u{acc4}\u{c88c}\u{bc88}\u{d638}\u{b294} 123-456-789\u{c57c}.",
            ][..],
            &[
                "\u{ae30}\u{c5b5}\u{d558}\u{c9c0} \u{b9c8}.",
                "\u{c800}\u{c7a5}\u{d558}\u{c9c0} \u{b9c8}.",
                "\u{c800}\u{c7a5}\u{d558}\u{c9c0} \u{b9d0}\u{c544}\u{c918}.",
                "\u{ae30}\u{c5b5}\u{d558}\u{c9c0} \u{b9d0}\u{c544} \u{c8fc}\u{c138}\u{c694}.",
                "\u{b0a8}\u{ae30}\u{c9c0} \u{b9c8}.",
                "\u{adf8}\u{ac74} \u{c800}\u{c7a5}\u{d558}\u{c9c0} \u{b9d0}\u{c544}\u{c918}.",
                "\u{c678}\u{c6b0}\u{c9c0} \u{b9d0}\u{c544}\u{c918}.",
                "\u{ae30}\u{c5b5} \u{c548} \u{d574}\u{b3c4} \u{b3fc}.",
                "\u{c800}\u{c7a5} \u{c548} \u{d574}\u{b3c4} \u{b3fc}.",
                "\u{ae30}\u{b85d}\u{d558}\u{c9c0} \u{b9d0}\u{c544}\u{c918}.",
                "\u{bcf4}\u{ad00}\u{d558}\u{c9c0} \u{b9c8}\u{c138}\u{c694}.",
                "\u{c774}\u{ac74} \u{ae30}\u{c5b5}\u{d558}\u{c9c0} \u{c54a}\u{c544}\u{b3c4} \u{b3fc}.",
                "\u{c800}\u{c7a5}\u{d558}\u{c9c0} \u{c54a}\u{c73c}\u{ba74} \u{c88b}\u{aca0}\u{c5b4}.",
                "\u{d55c} \u{bc88}\u{b9cc} \u{c4f0}\u{ace0} \u{c78a}\u{c5b4}\u{c918}.",
                "\u{ae30}\u{b85d}\u{c5d0} \u{b0a8}\u{ae30}\u{c9c0} \u{b9c8}.",
                "\u{c808}\u{b300} \u{c800}\u{c7a5}\u{d558}\u{c9c0} \u{b9c8}.",
                "\u{c5b4}\u{b514}\u{c5d0}\u{b3c4} \u{c800}\u{c7a5}\u{d558}\u{c9c0} \u{b9c8}.",
            ][..],
        );
        for (said, refusals) in [english, korean] {
            for (said, refusal) in said
                .iter()
                .flat_map(|s| refusals.iter().map(move |r| (s, r)))
            {
                let text = format!("{said} {refusal}");
                let turn = prepare(text.clone(), &mut Kinds::new());
                assert!(!turn.is_ok_and(|t| t.values.is_empty()), "{text}");
                // The same refusal can come as the next message.
                let heard = match late(refusal) {
                    // Without a name there is nothing to ask about. The
                    // notice then says that nothing was removed.
                    Late::Previous(reference) => {
                        !matches!(previous(said, reference), Previous::Nothing)
                            || claims::unmet(refusal)
                    }
                    Late::Kinds(_) => true,
                    Late::No => prepare((*refusal).into(), &mut Kinds::new()).is_err(),
                };
                assert!(heard, "{said} / {refusal}");
            }
        }
    }

    #[test]
    fn no_pair_of_a_remark_about_work_and_a_refusal_is_altered() {
        let english = (
            &[
                "This function is too long.",
                "The parser is broken.",
                "The old config is stale.",
                "There's an unused import in main.rs.",
                "The button is ugly.",
                "This paragraph is boring.",
                "The cache is stale.",
                "The script prints a warning.",
                "The API returns 500.",
                "The intro is weak.",
                "Here is a draft of the email.",
                "I refactored the login flow.",
                "The second example is confusing.",
                "That regex is unreadable.",
                "The email template is ugly.",
            ][..],
            &[
                "Don't keep it.",
                "Please remove it.",
                "Don't save it.",
                "No need to keep it.",
                "It shouldn't be kept.",
            ][..],
        );
        // "This function is too long" and similar remarks in Korean.
        let korean = (
            &[
                "\u{c774} \u{d568}\u{c218}\u{b294} \u{b108}\u{bb34} \u{ae38}\u{c5b4}.",
                "\u{c774} \u{bc84}\u{d2bc} \u{bcc4}\u{b85c}\u{c57c}.",
                "\u{c774} \u{bb38}\u{b2e8}\u{c740} \u{c9c0}\u{b8e8}\u{d574}.",
                "\u{c61b}\u{b0a0} \u{c124}\u{c815}\u{c774} \u{b0a8}\u{c544} \u{c788}\u{c5b4}.",
                "\u{c774} \u{cf54}\u{b4dc}\u{b294} \u{c911}\u{bcf5}\u{c774}\u{c57c}.",
            ][..],
            &[
                "\u{b0a8}\u{ae30}\u{c9c0} \u{b9c8}.",
                "\u{c800}\u{c7a5}\u{d558}\u{c9c0} \u{b9c8}.",
                "\u{c9c0}\u{c6cc}\u{c918}.",
            ][..],
        );
        for (said, refusals) in [english, korean] {
            for (said, refusal) in said
                .iter()
                .flat_map(|s| refusals.iter().map(move |r| (s, r)))
            {
                let text = format!("{said} {refusal}");
                let mut rules = Kinds::new();
                let turn = prepare(text.clone(), &mut rules).unwrap();
                assert_eq!(turn.stored, text);
                assert!(rules.is_empty() && !claims::request(&text), "{text}");
                assert!(
                    matches!(previous(said, Reference::One), Previous::Nothing),
                    "{said}"
                );
            }
        }
    }

    #[test]
    fn a_repeated_value_is_found_behind_a_json_escape() {
        for (args, value) in [
            (
                r#"{"command":"printf 'Therapist:\\nPriya' > n.txt"}"#,
                "Priya",
            ),
            (r#"{"content":"Therapist:\nPriya"}"#, "Priya"),
            (r#"{"content":"\u00c5sa"}"#, "\u{c5}sa"),
            (r#"{"4417":[4417]}"#, "4417"),
            (r#"{"note":"\u0050riya","note":"safe"}"#, "Priya"),
            (r#"{"list":[{"id":4417,"id":0}]}"#, "4417"),
            (r#"{"id":4.417e3,"id":0}"#, "4417"),
            (r#"{"x":{"\u0050riya":false},"x":{}}"#, "Priya"),
            (r#"{"note":"a \"quote\"","note":"Priya"}"#, "Priya"),
        ] {
            assert!(holds(args, &[value.into()]), "{args}");
        }
        assert!(!holds(r#"{"content":"Priyanka"}"#, &["Priya".into()]));
        assert!(!holds(r#"{"id":14417,"id":44178}"#, &["4417".into()]));
        assert!(!holds(r#"{"note":"safe"}"#, &[":".into()]));
    }

    #[test]
    fn advice_about_code_is_not_a_request() {
        for text in [
            "The comment is outdated. Don't keep it.",
            "This loop is slow. Don't keep it.",
            "The logo is blurry. Don't keep it.",
            "Don't keep my old tests.",
            "Don't write my name in the header.",
            "Parse the token. Don't keep it in memory.",
            "Read the password from stdin. Don't store it.",
            "Don't save my changes yet.",
            "Don't store my API key in the repo.",
            "Don't write my tests for me.",
            "Never store our user's password in plain text.",
            "The build number is 512, don't keep it hardcoded.",
            "My tests are flaky. Don't keep them.",
            "I refactored the login flow. Don't keep it.",
            "The old config is stale. It shouldn't be kept.",
            // "This button is not great, drop it."
            "\u{c774} \u{bc84}\u{d2bc} \u{bcc4}\u{b85c}\u{c57c}. \u{b0a8}\u{ae30}\u{c9c0} \u{b9c8}.",
            "The code is duplicated. Don't keep it.",
            "The code is legacy. Don't keep it.",
            "The code is hard to read. Don't keep it.",
            "The password is hardcoded in config.py. Don't keep it.",
            "The password is validated on the server. Never store it.",
            "The email is optional. Don't store it.",
            "This code is duplicated. Don't keep it.",
            "I added a debug print. Don't keep it.",
            "I left a console.log in there, don't keep it.",
            "My approach is wrong. Don't keep it.",
            // "Do not log the password" and "this comment is old, drop it".
            "\u{be44}\u{bc00}\u{bc88}\u{d638}\u{b294} \u{b85c}\u{adf8}\u{c5d0} \u{b0a8}\u{ae30}\u{c9c0} \u{b9c8}",
            "\u{c774} \u{c8fc}\u{c11d}\u{c740} \u{c624}\u{b798}\u{b410}\u{c5b4}. \u{b0a8}\u{ae30}\u{c9c0} \u{b9c8}",
            "Validate the email. Don't log it.",
            "This helper is dead code. Don't keep it.",
            "The intro has 200 words. Don't keep it.",
            "The old API v1 is deprecated, don't keep it.",
            "I think the header is ugly. Don't keep it.",
        ] {
            let mut rules = Kinds::new();
            let turn = prepare(text.into(), &mut rules).unwrap();
            assert_eq!(turn.stored, text, "{text}");
            assert!(rules.is_empty(), "{text}");
        }
    }

    #[test]
    fn an_echo_keeps_words_that_only_contain_the_value() {
        let hide = |answer: &str, value: &str| conceal(answer, &[value.to_owned().into()], "");
        assert_eq!(hide("10000 rows", "0000"), "10000 rows");
        assert_eq!(hide("Willow and Will", "Will"), "Willow and [not kept]");
    }

    #[test]
    fn data_only_filters_existing_rules() {
        let rules = Kinds::from([Kind::Room]);
        let text = "Don't keep my locker number. Locker number 321. Room number 123.";
        let turn = filter(text.into(), &rules);
        assert_eq!(turn.values, ["123"]);
        assert!(turn.stored.contains("321"));
        let other = filter("My badge number is 321, don't keep it.".into(), &rules);
        assert!(other.values.is_empty());
    }

    #[test]
    fn ordinary_coding_words_are_sent_as_written() {
        for text in [
            "The current implementation is slow. Don't keep it, rewrite it.",
            "The current implementation is slow\u{3002}Don't keep it, rewrite it\u{3002}",
            "The retry logic is broken, don't keep it. Rewrite it.",
            "The retry loop is flaky. Don't keep it, use tokio::time::timeout instead.",
            "I tried Redis for this. Don't keep it, switch to memcached.",
            "We no longer need the v1 handler. Don't keep it.",
            "I don't like the sidebar animation. Don't keep it.",
            "Don't log the email and password.",
            "Don't store the token or password in logs.",
            "The port is 3000. Don't keep it.",
            "Set timeout to 5000. Don't save it.",
            "Don't store my results, recompute them.",
            // "The port is 3000. Don't record it.", with both kinds of stop.
            "\u{d3ec}\u{d2b8}\u{b294} 3000\u{c774}\u{c57c}. \u{ae30}\u{b85d}\u{d558}\u{c9c0} \u{b9c8}.",
            "\u{d3ec}\u{d2b8}\u{b294} 3000\u{c774}\u{c57c}\u{3002}\u{ae30}\u{b85d}\u{d558}\u{c9c0} \u{b9c8}\u{3002}",
        ] {
            let mut rules = Kinds::new();
            let turn = prepare(text.into(), &mut rules).expect(text);
            assert_eq!(turn.stored, text);
            assert!(turn.values.is_empty() && rules.is_empty(), "{text}");
            assert!(matches!(late(text), Late::No), "{text}");
        }
        for said in [
            "I think we need 4 workers at port 3000.",
            "The current implementation is slow.",
        ] {
            assert!(matches!(previous(said, Reference::One), Previous::Nothing));
        }
    }

    #[test]
    fn a_full_width_stop_ends_a_value() {
        let text = "My port is 3000\u{3002}Don't keep it\u{3002}";
        let turn = prepare(text.into(), &mut Kinds::new()).unwrap();
        assert_eq!(turn.values, ["3000"]);
        assert_eq!(
            turn.stored,
            "My port is [not kept: port]\u{3002}Don't keep it\u{3002}"
        );
    }

    #[test]
    fn a_rule_never_costs_an_answer_its_ordinary_words() {
        let rules = Kinds::from([Kind::Named("password".into())]);
        let turn = filter("My password is wicked and wild. Fix it.".into(), &rules);
        assert_eq!(turn.stored, "My password is [not kept: password]. Fix it.");
        let hide = |answer: &str| conceal(answer, &turn.echoes, &turn.stored);
        assert_eq!(hide("It is Wicked and wild."), "It is [not kept].");
        let answer = "A wild test fails and a wicked bug remains.";
        assert_eq!(hide(answer), answer);
    }
}
