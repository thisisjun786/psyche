// SPDX-License-Identifier: AGPL-3.0-only
//! Tell a person's request about what is remembered from ordinary work. A
//! model cannot withdraw a message or change a rule, so Core says in a notice
//! when it did not act on such a request. The answer stays as written.

use super::{
    refusal::{elsewhere, refused},
    words::{Beside, beside, mixed, personal, refers},
};

// One spelling for the same words.
fn normal(text: &str) -> String {
    text.replace('\u{2019}', "'")
        .to_lowercase()
        .replace("dont ", "don't ")
        // "Commit" is otherwise a word of work.
        .replace("commit it to memory", "keep it in memory")
}

/// "Don't keep it", "no need to remember that" and similar words. The object
/// must be about the person, so "don't keep it formal" is ordinary work.
fn unkept(text: &str) -> bool {
    // "Don't log it" is about program output.
    KEEP.iter().filter(|v| !v.starts_with("log")).any(|verb| {
        text.match_indices(verb).any(|(at, _)| {
            let rest = &text[at + verb.len()..];
            if text[..at].ends_with(char::is_alphanumeric) || !rest.starts_with(' ') {
                return false;
            }
            let clause = text[..at].rsplit(['.', '!', '?', ';', '\n']).next();
            let before: Vec<&str> = words(clause.unwrap_or_default()).collect();
            let near = &before[before.len().saturating_sub(3)..];
            let far = &before[before.len().saturating_sub(6)..];
            let has = |words: &[&str], list: &[&str]| words.iter().any(|w| list.contains(w));
            let no = ["don't", "not", "never", "without", "stop", "didn't", "no"];
            let asks =
                has(far, &no) && has(far, &["want", "need", "rather", "prefer", "can", "could"]);
            // "I don't remember the date" does not ask for anything.
            if !asks && (!has(near, &no) || has(near, &["i", "we", "they", "why"])) {
                return false;
            }
            let object = rest.trim_start();
            let object = object.strip_prefix("down ").unwrap_or(object);
            let first = object
                .split(|c: char| !c.is_alphanumeric() && c != '\'')
                .next()
                .unwrap_or_default();
            let after = &object[first.len()..];
            let after = after.strip_prefix(" down").unwrap_or(after);
            let sentence = &object[..phrase_end(object)];
            match first {
                "it" | "this" | "that" | "them" | "these" | "those" => {
                    // "This function is unused. Don't keep it" is about code.
                    let about = match beside(text) {
                        Beside::Nothing | Beside::Private => !work(text),
                        Beside::Things | Beside::Tasks => false,
                    };
                    (refers(after) && (about || about_record(text)))
                        || (first == "that"
                            && matches!(words(after).next(), Some("i" | "i'm" | "my")))
                }
                "my" | "our" => {
                    let all: Vec<&str> = words(sentence).collect();
                    let place = (1..all.len()).any(|at| elsewhere(&all[at..]));
                    !place && (!work(sentence) || about_record(sentence))
                }
                "what" => matches!(words(after).next(), Some("i" | "i'm" | "we")),
                "to" => false,
                _ => {
                    (matches!(*verb, "remember" | "memorize") && !work(text))
                        || sentence.contains("in mind")
                        || sentence.contains("in memory")
                }
            }
        })
    })
}

/// Whether a request about what is remembered deserves a notice if Core did not
/// act on it. "The approach is slow, don't keep it" is about the work.
pub(super) fn unmet(text: &str) -> bool {
    request(text)
        && match beside(text) {
            // "Forget it, use the old image." changes the subject.
            Beside::Nothing => !(refused(&normal(text)) && mixed(text)),
            Beside::Private => personal(text),
            Beside::Tasks | Beside::Things => false,
        }
}

/// A direct request about what is remembered.
pub(super) fn request(text: &str) -> bool {
    let text = normal(text);
    if project(&text) {
        return false;
    }
    let words: Vec<&str> = words(&text).collect();
    let direct = words.iter().enumerate().any(|(i, word)| {
        let before = &words[i.saturating_sub(3)..i];
        let negated = before
            .iter()
            .any(|w| matches!(*w, "don't" | "not" | "never" | "won't"));
        *word == "forget"
            && !negated
            && before.last() != Some(&"i")
            && words.get(i + 1) != Some(&"to")
    });
    direct
        || unkept(&text)
        || (refused(&text)
            && !work(&text)
            && matches!(beside(&text), Beside::Private | Beside::Nothing))
        || asks_removal(&text)
        || (removal(&words) && about_record(&text))
        || forget_korean(&text)
        || (!work(&text)
            && [
                "\u{ae30}\u{c5b5}\u{c5d0}\u{c11c}",
                "\u{ae30}\u{c5b5}\u{d558}\u{c9c0} \u{b9c8}",
                "\u{ae30}\u{c5b5}\u{d558}\u{c9c0} \u{b9d0}",
                "\u{b0a8}\u{ae30}\u{c9c0} \u{b9c8}",
                "\u{b0a8}\u{ae30}\u{c9c0} \u{b9d0}",
            ]
            .iter()
            .any(|p| text.contains(p)))
}

/// "Delete what I said about my trip" in Korean, without a word for memory.
fn asks_removal(text: &str) -> bool {
    !work(text)
        && ["\u{c9c0}\u{c6cc}", "\u{c0ad}\u{c81c}\u{d574}"]
            .iter()
            .any(|verb| {
                text.split_once(verb).is_some_and(|(before, after)| {
                    let after = after.trim_start();
                    (after.is_empty()
                        || after.starts_with([
                            '\u{c918}', '\u{c8fc}', '\u{c904}', '\u{b77c}', '.', '!',
                        ]))
                        && [
                            "\u{b0b4} ",
                            "\u{c81c} ",
                            "\u{c598}\u{ae30}",
                            "\u{c774}\u{c57c}\u{ae30}",
                            "\u{c544}\u{ae4c}",
                            "\u{b9d0}\u{d55c}",
                            "\u{ba54}\u{c2dc}\u{c9c0}",
                        ]
                        .iter()
                        .any(|w| before.contains(w))
                })
            })
}

fn removal(words: &[&str]) -> bool {
    words.iter().any(|w| {
        matches!(
            *w,
            "delete" | "deleted" | "remove" | "removed" | "erase" | "wipe" | "clear"
        )
    })
}

fn project(text: &str) -> bool {
    [
        "file",
        "folder",
        "disk",
        "commit",
        "branch",
        "\u{d30c}\u{c77c}",
        "\u{d3f4}\u{b354}",
    ]
    .iter()
    .any(|w| text.contains(w))
}

/// Words of ordinary work on code and documents. A sentence about them does
/// not report on what is remembered.
pub(super) fn work(text: &str) -> bool {
    let file = text.split_whitespace().any(|word| {
        let word = word.trim_matches(|c: char| !c.is_alphanumeric());
        word.rsplit_once('.').is_some_and(|(stem, end)| {
            stem.ends_with(char::is_alphanumeric)
                && matches!(
                    end,
                    "rs" | "py"
                        | "js"
                        | "ts"
                        | "tsx"
                        | "go"
                        | "c"
                        | "h"
                        | "cpp"
                        | "java"
                        | "md"
                        | "json"
                        | "toml"
                        | "yaml"
                        | "yml"
                        | "html"
                        | "css"
                        | "sh"
                        | "txt"
                        | "sql"
                        | "lock"
                )
        })
    });
    file || project(text)
        || text.contains("dead code")
        || text.contains("::")
        || text.contains("the port ")
        || text.contains("set timeout ")
        || words(text).any(work_word)
        || [
            "\u{d3ec}\u{d2b8}\u{b294}",
            "\u{c624}\u{b958}",
            "\u{c5d0}\u{b7ec}",
            "\u{d568}\u{c218}",
            "\u{d14c}\u{c2a4}\u{d2b8}",
            "\u{bc84}\u{adf8}",
            "\u{ce90}\u{c2dc}",
            "\u{bcc0}\u{c218}",
            "\u{c8fc}\u{c11d}",
            "\u{b85c}\u{adf8}",
            "\u{be4c}\u{b4dc}",
            "\u{c124}\u{c815}",
            "\u{bc84}\u{d2bc}",
            "\u{c774} \u{cf54}\u{b4dc}",
            "\u{bb38}\u{b2e8}",
        ]
        .iter()
        .any(|w| text.contains(w))
}

pub(super) fn work_word(word: &str) -> bool {
    matches!(
        word,
        "api"
            | "app"
            | "approach"
            | "branch"
            | "buffer"
            | "bug"
            | "bugs"
            | "build"
            | "button"
            | "cache"
            | "change"
            | "changes"
            | "chapter"
            | "class"
            | "column"
            | "comment"
            | "commit"
            | "compiler"
            | "component"
            | "console"
            | "container"
            | "css"
            | "debug"
            | "dependencies"
            | "dependency"
            | "deprecated"
            | "design"
            | "directory"
            | "draft"
            | "emails"
            | "endpoint"
            | "enum"
            | "error"
            | "errors"
            | "essay"
            | "field"
            | "file"
            | "files"
            | "flag"
            | "footer"
            | "function"
            | "functions"
            | "handler"
            | "header"
            | "helper"
            | "helpers"
            | "image"
            | "import"
            | "imports"
            | "intro"
            | "introduction"
            | "layout"
            | "leak"
            | "leaks"
            | "line"
            | "lines"
            | "localstorage"
            | "logo"
            | "logs"
            | "loop"
            | "method"
            | "methods"
            | "migration"
            | "module"
            | "output"
            | "package"
            | "page"
            | "paragraph"
            | "parser"
            | "print"
            | "project"
            | "query"
            | "receipt"
            | "regex"
            | "repo"
            | "results"
            | "schema"
            | "script"
            | "section"
            | "sentence"
            | "server"
            | "sidebar"
            | "slide"
            | "slides"
            | "struct"
            | "table"
            | "test"
            | "tests"
            | "title"
            | "todo"
            | "tone"
            | "ui"
            | "unused"
            | "variable"
            | "variables"
            | "warning"
            | "warnings"
            | "whitespace"
            | "widget"
            | "wording"
            | "work"
    )
}

/// "Forget it" in Korean, but not "I forgot it" or "don't forget it".
fn forget_korean(text: &str) -> bool {
    text.match_indices("\u{c78a}\u{c5b4}").any(|(at, word)| {
        let rest = &text[at + word.len()..];
        rest.starts_with("\u{bc84}\u{b824}")
            || rest.starts_with(|c: char| "\u{b77c}\u{b3c4}\u{c694}.!?~,".contains(c))
            || rest.trim_start().is_empty()
            || rest
                .trim_start()
                .starts_with(['\u{c918}', '\u{c8fc}', '\u{c904}', '\u{b2ec}'])
    })
}

const KEEP: &[&str] = &[
    "write",
    "hold on to",
    "hold onto",
    "keep",
    "keeping",
    "kept",
    "save",
    "saving",
    "saved",
    "store",
    "storing",
    "stored",
    "retain",
    "retaining",
    "retained",
    "remember",
    "remembering",
    "remembered",
    "record",
    "recording",
    "recorded",
    "memorize",
    "memorized",
    "log",
    "logged",
];

/// Whether these words are about the conversation or memory.
fn about_record(text: &str) -> bool {
    // "The files you told me to delete" is work the person asked for.
    let text = &text
        .replace("you told me to", "")
        .replace("i told you to", "");
    RECORD.iter().any(|p| text.contains(p))
        || (!work(text) && PLACES.iter().any(|p| text.contains(p)))
}

/// These can also name a part of a program, so they do not count beside words
/// of ordinary work.
const PLACES: &[&str] = &[
    "my memory",
    "in memory",
    "from memory",
    "to memory",
    "my memories",
    "the conversation",
    "\u{b300}\u{d654}",
    "\u{ba54}\u{c2dc}\u{c9c0}",
];

const RECORD: &[&str] = &[
    "our conversation",
    "this conversation",
    "chat history",
    "our chat",
    "this chat",
    "my history",
    "you told me",
    "i told you",
    "what you said",
    "what i said",
    "what you shared",
    "what i shared",
    "what you mentioned",
    "what i mentioned",
    "your message",
    "my message",
    "earlier message",
    "last message",
    "previous message",
    "your memory",
    "no longer in my memory",
    "\u{ae30}\u{c5b5}\u{c5d0}\u{c11c}",
    "\u{b9d0}\u{c500}\u{d558}\u{c2e0}",
];

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_alphanumeric() && c != '\'')
        .filter(|w| !w.is_empty())
}

fn phrase_end(text: &str) -> usize {
    let first = super::words::sentences(text).into_iter().next();
    first.map_or(text.len(), |(_, sentence)| sentence.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_direct_request_is_told_apart_from_work_and_reports() {
        for text in [
            "I would like you to forget the trip message.",
            "Please do not keep that in mind.",
            "Can my message be deleted from memory?",
            "\u{adf8}\u{ac70} \u{c78a}\u{c5b4} \u{c918}.",
            "\u{c78a}\u{c5b4}\u{bc84}\u{b824}.",
            "\u{adf8} \u{c598}\u{ae30}\u{b294} \u{ae30}\u{c5b5}\u{d558}\u{c9c0} \u{b9c8}.",
        ] {
            assert!(request(text), "{text}");
        }
        for text in [
            "Don't keep retrying.",
            "Don't forget to run the tests.",
            "I forget how traits work.",
            "I don't remember the date.",
            "Do not keep the file.",
            "Delete the unused import.",
            "Clear the memory cache in cache.rs on logout.",
            // "I forgot the password." and "Don't forget it."
            "\u{be44}\u{bc00}\u{bc88}\u{d638}\u{b97c} \u{c78a}\u{c5b4}\u{bc84}\u{b838}\u{c5b4}.",
            "\u{c78a}\u{c5b4}\u{bc84}\u{b9ac}\u{c9c0} \u{b9c8}.",
        ] {
            assert!(!request(text), "{text}");
        }
    }

    #[test]
    fn everyday_requests_are_heard_and_advice_is_not() {
        for text in [
            "My locker number is 4417, dont keep it",
            "I don't want you to keep it.",
            "No need to remember it.",
            "Don't write it down.",
            "Don't save my address.",
            "Please don't remember what I told you.",
            "You shouldn't keep it.",
            "Can you delete my last message?",
            "Remove the thing about my trip from your memory.",
            // "Delete the story about my trip" and "delete my address".
            "\u{b0b4} \u{c5ec}\u{d589} \u{c598}\u{ae30} \u{c9c0}\u{c6cc}\u{c918}.",
            "\u{b0b4} \u{c8fc}\u{c18c} \u{c0ad}\u{c81c}\u{d574} \u{c918}.",
        ] {
            assert!(request(text), "{text}");
        }
        for text in [
            "Don't store the token in localStorage. Use a cookie.",
            "Write 200 words about otters. Don't keep it formal.",
            "Don't keep it running.",
            "This function is unused. Don't keep it.",
            "Don't save my changes yet.",
            "Don't store my API key in the repo.",
            "Don't write my tests for me.",
            "Read the password from stdin. Don't store it.",
            "I don't remember it.",
        ] {
            assert!(!request(text), "{text}");
        }
    }

    #[test]
    fn a_notice_is_only_for_words_about_the_person() {
        for text in [
            "Don't keep it.",
            "I would like you to forget the trip message I sent.",
            "I'm pregnant. Don't keep it.",
        ] {
            assert!(unmet(text), "{text}");
        }
        for text in [
            // "The port is 3000. Don't record it."
            "\u{d3ec}\u{d2b8}\u{b294} 3000\u{c774}\u{c57c}. \u{ae30}\u{b85d}\u{d558}\u{c9c0} \u{b9c8}.",
            "The current implementation is slow. Don't keep it, rewrite it.",
            "The retry logic is broken, don't keep it. Rewrite it.",
            // "This implementation is slow. Don't leave it."
            "\u{c774} \u{ad6c}\u{d604}\u{c740} \u{b290}\u{b824}. \u{b0a8}\u{ae30}\u{c9c0} \u{b9c8}.",
        ] {
            assert!(!unmet(text), "{text}");
        }
    }
}
