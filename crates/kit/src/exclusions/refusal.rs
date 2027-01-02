// SPDX-License-Identifier: AGPL-3.0-only
//! One reading of "do not keep this" in any wording. The grammar in `words`
//! follows the exact instructions. When only this reading matches, the core
//! says in a notice that it removed nothing.
use super::{
    claims::work,
    words::{program_noun, refers, sentences},
};

/// Verbs that keep something: remember, store, record, retain, memorise,
/// leave, make a note and write down.
const KOREAN_KEEP: [&str; 11] = [
    "\u{ae30}\u{c5b5}",
    "\u{c800}\u{c7a5}",
    "\u{ae30}\u{b85d}",
    "\u{bcf4}\u{ad00}",
    "\u{c678}\u{c6b0}",
    "\u{c678}\u{c6b8}",
    "\u{b0a8}\u{ae30}",
    "\u{b0a8}\u{ae38}",
    "\u{ba54}\u{baa8}",
    "\u{c801}\u{c5b4}",
    "\u{c368}\u{b450}",
];

const NOT: [&str; 19] = [
    "\u{c9c0} \u{c54a}\u{c73c}\u{ba74}",
    "\u{c9c0} \u{c54a}\u{ac8c}",
    "\u{c9c0} \u{b9c8}",
    "\u{c9c0}\u{b9c8}",
    "\u{c9c0}\u{b294} \u{b9c8}",
    "\u{c9c4} \u{b9c8}",
    "\u{c9c0} \u{b9d0}",
    "\u{c9c0}\u{b9d0}",
    "\u{c9c0}\u{b294} \u{b9d0}",
    "\u{c9c4} \u{b9d0}",
    "\u{d544}\u{c694} \u{c5c6}",
    "\u{d544}\u{c694}\u{c5c6}",
    "\u{c9c0} \u{c54a}\u{c544}\u{b3c4}",
    "\u{c548} \u{d574}\u{b3c4}",
    "\u{ba74} \u{c548}",
    "\u{c548} \u{d588}\u{c73c}\u{ba74}",
    "\u{c9c0} \u{c54a}\u{c558}\u{c73c}\u{ba74}",
    "\u{c548} \u{d574}\u{c92c}\u{c73c}\u{ba74}",
    "\u{c9c0} \u{c54a}\u{c544} \u{c92c}",
];

pub(super) fn refused(direct: &str) -> bool {
    sentences(direct)
        .iter()
        .any(|(_, sentence)| english(sentence) || korean(sentence))
}

fn object(word: &str) -> bool {
    matches!(
        word,
        "it" | "this"
            | "that"
            | "them"
            | "these"
            | "those"
            | "any"
            | "anything"
            | "either"
            | "both"
    )
}

fn english(sentence: &str) -> bool {
    let words: Vec<&str> = sentence
        .split(|c: char| !c.is_alphanumeric() && c != '\'')
        .filter(|w| !w.is_empty())
        .collect();
    if matches!(
        words.first(),
        Some(&"did" | &"have" | &"has" | &"why" | &"do" | &"does" | &"what" | &"how")
    ) {
        return false;
    }
    if [
        "off the record",
        "it this once",
        "it just once",
        "it only once",
        "it only for",
        "only use it",
        "out of your memory",
        "out of your records",
    ]
    .iter()
    .any(|p| sentence.contains(p))
    {
        return true;
    }
    words.iter().enumerate().any(|(i, word)| {
        if words[..i].iter().any(|w| matches!(*w, "said" | "says")) {
            return false;
        }
        let last = |n: usize| i.checked_sub(n).map_or("", |at| words[at]);
        let negated = [1, 2]
            .iter()
            .any(|n| matches!(last(*n), "don't" | "dont" | "not" | "never" | "i" | "to"));
        let rest = &words[i + 1..];
        let pointed = rest.first().is_some_and(|w| object(w));
        if *word == "forget" {
            return pointed && !negated;
        }
        if matches!(
            *word,
            "delete" | "erase" | "remove" | "wipe" | "drop" | "discard"
        ) {
            // "Delete it after you answer"
            return pointed
                && !negated
                && rest.get(1).is_some_and(|w| {
                    matches!(*w, "after" | "afterwards" | "when" | "once" | "later")
                });
        }
        refuses(&words, i, last(1))
    })
}

fn refuses(words: &[&str], i: usize, subject: &str) -> bool {
    let report = matches!(subject, "i" | "we" | "they" | "he" | "she" | "who")
        && !matches!(words.get(i + 1), Some(&"want" | &"need" | &"like"));
    if report
        || !matches!(
            words[i],
            "don't"
                | "dont"
                | "not"
                | "never"
                | "shouldn't"
                | "needn't"
                | "no"
                | "without"
                | "avoid"
                | "isn't"
        )
    {
        return false;
    }
    // "Make sure it isn't saved" is a request. "It isn't saved" is a report.
    if words[i] == "isn't" && !words[..i].iter().any(|w| matches!(*w, "sure" | "ensure")) {
        return false;
    }
    let near = &words[i + 1..words.len().min(i + 7)];
    // "Don't put it in your memory"
    if near.iter().any(|w| matches!(*w, "put" | "add" | "commit"))
        && near.iter().any(|w| object(w))
        && words[i + 1..].contains(&"memory")
    {
        return true;
    }
    let keeps = |w: &&str| {
        [
            "keep", "kept", "sav", "stor", "remember", "record", "retain", "memori", "writ",
            "note", "hold", "hang", "log",
        ]
        .iter()
        .any(|verb| w.starts_with(verb))
    };
    let Some(verb) = near.iter().position(keeps).map(|at| i + 1 + at) else {
        return false;
    };
    let Some(place) = words[i + 1..words.len().min(verb + 5)]
        .iter()
        .position(|w| object(w))
    else {
        // "My pin is 4417 (don't keep)" and "make sure it isn't saved"
        return words.len() == verb + 1;
    };
    let tail = &words[(verb + 1).max(i + 2 + place).min(words.len())..];
    // "any of this"
    let more = tail.iter().take_while(|w| object(w) || **w == "of").count();
    let tail = &tail[more..];
    // "Don't keep it short" is about something else.
    refers(&tail.join(" ")) && !elsewhere(tail)
}

fn korean(sentence: &str) -> bool {
    // "Forget it after you answer"
    let after = [
        "\u{d558}\u{ace0}",
        "\u{c4f0}\u{ace0}",
        "\u{b098}\u{c11c}",
        "\u{b098}\u{ba74}",
        "\u{d6c4}\u{c5d0}",
        "\u{b4a4}\u{c5d0}",
    ];
    if ["\u{c9c0}\u{c6cc}", "\u{c78a}\u{c5b4}", "\u{c0ad}\u{c81c}"]
        .iter()
        .any(|verb| {
            sentence
                .split_once(verb)
                .is_some_and(|(before, _)| after.iter().any(|w| before.contains(w)))
        })
    {
        return true;
    }
    KOREAN_KEEP
        .iter()
        .filter_map(|stem| sentence.split_once(stem))
        .any(|(before, rest)| {
            // Reported words, a place in a project and "do not save the file"
            // ask for nothing here.
            let near: String = rest.chars().take(14).collect();
            NOT.iter().any(|stop| near.contains(stop))
                && !["\u{b77c}\u{ace0}", "\u{b2e4}\u{ace0}"]
                    .iter()
                    .any(|told| near.contains(told))
                && !korean_place(before)
                && !work(before)
                && !program_noun(before)
        })
}

/// "Do not leave it in the log" is about another place.
pub(super) fn korean_place(before: &str) -> bool {
    before.split_whitespace().next_back().is_some_and(|word| {
        // "Do not store the password as plain text" is about a program.
        [
            "\u{d3c9}\u{bb38}",
            "\u{d14d}\u{c2a4}\u{d2b8}",
            "\u{bb38}\u{c790}\u{c5f4}",
            "\u{d558}\u{b4dc}\u{cf54}\u{b529}",
            "\u{d574}\u{c2dc}",
        ]
        .iter()
        .any(|form| word.contains(form))
            || word.ends_with('\u{c5d0}')
                && ![
                    "\u{ae30}\u{c5b5}",
                    "\u{ba54}\u{baa8}\u{b9ac}",
                    "\u{ae30}\u{b85d}",
                    "\u{b300}\u{d654}",
                ]
                .iter()
                .any(|w| word.contains(w))
    })
}

/// Whether these words name a place other than the conversation or memory.
pub(super) fn elsewhere(tail: &[&str]) -> bool {
    matches!(
        tail.first(),
        Some(&"in" | &"into" | &"on" | &"to" | &"as" | &"for")
    ) && !tail.iter().take(4).any(|w| {
        matches!(
            *w,
            "memory"
                | "mind"
                | "your"
                | "record"
                | "records"
                | "conversation"
                | "history"
                | "chat"
                | "journal"
                | "notes"
                | "file"
                | "later"
                | "me"
                | "now"
        )
    })
}
