// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! A model cannot withdraw a message or change a rule. Only the core does, and
//! it reports that with a receipt. A model sentence that claims either one is
//! therefore never evidence. Replace it with what the core has recorded.

use super::{
    refusal::{elsewhere, refused},
    words::{Beside, beside, refers},
};

// One spelling for the same words.
fn normal(text: &str) -> String {
    text.replace('\u{2019}', "'")
        .to_lowercase()
        .replace("dont ", "don't ")
}

/// "Don't keep it", "no need to remember that" and similar words. The object
/// must be about the person, so "don't keep it formal" is ordinary work.
fn unkept(text: &str, asks_core: bool) -> bool {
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
            let sentence = &object[..sentence(object).unwrap_or(object.len())];
            match first {
                "it" | "this" | "that" | "them" | "these" | "those" => {
                    // "This function is unused. Don't keep it" is about code.
                    let about = match beside(text) {
                        Beside::Nothing | Beside::Private => !work(text),
                        Beside::Things => !asks_core && !work(text),
                        Beside::Tasks => false,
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

/// A direct request about what is remembered. If the core did not act on it,
/// the answer always says so, whatever words the model chose.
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
        || unkept(&text, true)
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
        || words(text).any(work_word)
        || [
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
            | "directory"
            | "draft"
            | "emails"
            | "endpoint"
            | "enum"
            | "error"
            | "errors"
            | "essay"
            | "file"
            | "files"
            | "flag"
            | "footer"
            | "function"
            | "functions"
            | "header"
            | "helper"
            | "helpers"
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
            | "schema"
            | "script"
            | "section"
            | "sentence"
            | "server"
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

/// Whether the person's words ask for something to be forgotten or not kept.
/// This only decides how closely to read the next answers.
pub(super) fn wish(text: &str) -> bool {
    let text = normal(text);
    let words: Vec<&str> = words(&text).collect();
    let has = |phrases: &[&str]| phrases.iter().any(|p| text.contains(p));
    let forget = words.iter().enumerate().any(|(i, word)| {
        matches!(*word, "forget" | "forgotten")
            && !words[i.saturating_sub(2)..i]
                .iter()
                .any(|w| matches!(*w, "don't" | "not" | "never" | "won't"))
            && words.get(i + 1) != Some(&"to")
    });
    let remove = removal(&words) && about_record(&text);
    forget
        || unkept(&text, false)
        || remove
        || forget_korean(&text)
        || asks_removal(&text)
        || (refused(&text) && !work(&text) && !matches!(beside(&text), Beside::Tasks))
        || has(&[
            "use it once",
            "off the record",
            "\u{ae30}\u{c5b5}\u{c5d0}\u{c11c}",
            "\u{ae30}\u{c5b5}\u{d558}\u{c9c0}",
            "\u{c800}\u{c7a5}\u{d558}\u{c9c0}",
            "\u{b0a8}\u{ae30}\u{c9c0}",
            "\u{ae30}\u{b85d}\u{d558}\u{c9c0}",
            "\u{bcf4}\u{ad00}\u{d558}\u{c9c0}",
        ])
        || (has(&["\u{c9c0}\u{c6cc}", "\u{c0ad}\u{c81c}"])
            && has(&[
                "\u{b9d0}",
                "\u{ba54}\u{c2dc}\u{c9c0}",
                "\u{ae30}\u{c5b5}",
                "\u{b300}\u{d654}",
            ]))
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

/// `heard` means the person recently made such a request. Without one, only a
/// sentence that names the conversation or memory is a claim.
fn claims(sentence: &str, heard: bool, private: bool) -> bool {
    // The core's own mark in place of a value is not the model's claim.
    let text = normal(sentence).replace("[not kept", "[");
    // A question, an offer or advice does not report a result.
    if text
        .trim_end_matches(['"', '*', ' ', '\n', ')'])
        .ends_with('?')
    {
        return false;
    }
    let record = about_record(&text);
    if !record && (!heard || work(&text)) {
        return false;
    }
    if korean(&text, private) || text.contains("no longer in my memory") {
        return true;
    }
    let all: Vec<&str> = words(&text).collect();
    if heard
        && !private
        && matches!(
            all[..],
            ["done" | "forgotten" | "deleted" | "removed" | "erased" | "gone"]
        )
    {
        return true;
    }
    // "I removed the old banner" is about something else.
    let refers = all.iter().any(|w| {
        matches!(
            w.split('\'').next().unwrap_or_default(),
            "it" | "that"
                | "this"
                | "them"
                | "those"
                | "these"
                | "everything"
                | "anything"
                | "your"
                | "message"
                | "messages"
                | "detail"
                | "details"
                | "number"
                | "password"
                | "code"
                | "address"
                | "name"
                | "information"
                | "info"
                | "note"
                | "memory"
                | "trace"
                | "traces"
        )
    });
    if !record && !refers && all.len() > 3 {
        return false;
    }
    // "I removed the phone number from the resume" names another place.
    let place = all.iter().enumerate().any(|(i, w)| {
        matches!(*w, "from" | "in") && {
            let tail = &all[i + 1..all.len().min(i + 4)];
            !tail.is_empty()
                && !tail.iter().any(|w| {
                    matches!(
                        *w,
                        "my" | "memory"
                            | "mind"
                            | "record"
                            | "records"
                            | "conversation"
                            | "chat"
                            | "history"
                            | "journal"
                            | "notes"
                            | "here"
                            | "now"
                            | "storage"
                            | "database"
                            | "it"
                            | "this"
                    )
                })
        }
    });
    if !record && place {
        return false;
    }
    all.iter().enumerate().any(|(i, word)| {
        let before = &all[i.saturating_sub(5)..i];
        let near = &all[i.saturating_sub(3)..i];
        let any = |list: &[&str]| near.iter().any(|w| list.contains(w));
        let hypothetical = all[..i]
            .iter()
            .any(|w| matches!(*w, "if" | "unless" | "until" | "whether"))
            || before.iter().any(|w| {
                matches!(
                    *w,
                    "if" | "once"
                        | "when"
                        | "until"
                        | "unless"
                        | "whether"
                        | "can"
                        | "could"
                        | "can't"
                        | "cannot"
                        | "couldn't"
                        | "unable"
                        | "would"
                        | "should"
                        | "may"
                        | "might"
                )
            });
        if hypothetical {
            return false;
        }
        let negated = any(&[
            "not", "don't", "didn't", "won't", "haven't", "hasn't", "isn't", "wasn't", "aren't",
            "weren't", "never", "nothing", "no",
        ]);
        let done = matches!(
            *word,
            "removed"
                | "deleted"
                | "erased"
                | "cleared"
                | "wiped"
                | "forgotten"
                | "forgot"
                | "purged"
                | "discarded"
                | "dropped"
                | "gone"
        );
        let doing = matches!(
            *word,
            "remove" | "delete" | "erase" | "clear" | "wipe" | "forget" | "purge" | "discard"
        );
        if done || doing {
            let subject = near.is_empty()
                || any(&[
                    "i",
                    "i've",
                    "we",
                    "we've",
                    "it's",
                    "that's",
                    "is",
                    "are",
                    "was",
                    "were",
                    "been",
                    "now",
                    "consider",
                    "has",
                    "have",
                    "successfully",
                    "and",
                ]);
            let promise = any(&["i'll", "will", "we'll"]) && !any(&["you", "you'll"]);
            // The person can remove things. Instructions to them are true.
            let theirs = any(&["you", "you'll", "you've", "to"]);
            return !negated && !theirs && ((done && subject) || promise);
        }
        if !private && KEEP.contains(word) {
            // "It stays saved" and "not to keep" promise nothing.
            let refuses = any(&[
                "won't", "didn't", "haven't", "hasn't", "isn't", "wasn't", "aren't", "weren't",
                "never",
            ]) || near.windows(2).any(|w| {
                w[1] == "not"
                    && matches!(
                        w[0],
                        "will"
                            | "did"
                            | "have"
                            | "has"
                            | "is"
                            | "was"
                            | "are"
                            | "am"
                            | "i'm"
                            | "been"
                            | "it's"
                            | "i'll"
                            | "were"
                    )
            }) || (near.contains(&"don't") && near.contains(&"i"))
                || near.windows(2).any(|w| w == ["no", "longer"])
                || (near.contains(&"without") && word.ends_with("ing"));
            return refuses && !near.contains(&"you");
        }
        false
    })
}

fn korean(text: &str, private: bool) -> bool {
    let conditional = [
        "\u{b824}\u{ba74}",
        "\u{c73c}\u{ba74} ",
        "\u{c218} \u{c5c6}",
        "\u{c218} \u{c788}",
        "\u{babb}\u{d588}",
        "\u{babb}\u{d569}",
        "\u{babb}\u{d574}",
    ]
    .iter()
    .any(|p| text.contains(p));
    !conditional
        && ([
            "\u{c78a}\u{c5c8}",
            "\u{c78a}\u{c744}\u{ac8c}",
            "\u{c78a}\u{aca0}",
            "\u{c9c0}\u{c6e0}",
            "\u{c9c0}\u{c6b0}\u{ace0}",
            "\u{be90}",
            "\u{be7c}\u{ace0}",
            "\u{be7c}\u{aca0}",
            "\u{be84}\u{ac8c}",
            "\u{c0ad}\u{c81c}\u{d558}\u{ace0}",
            "\u{c9c0}\u{c6b8}\u{ac8c}",
            "\u{c9c0}\u{c6b0}\u{aca0}",
            "\u{c9c0}\u{c6cc}\u{c84c}",
            "\u{c0ad}\u{c81c}\u{d588}",
            "\u{c0ad}\u{c81c}\u{b410}",
            "\u{c0ad}\u{c81c}\u{b418}\u{c5c8}",
            "\u{c0ad}\u{c81c}\u{d560}\u{ac8c}",
            "\u{c0ad}\u{c81c}\u{d558}\u{aca0}",
            "\u{c0ad}\u{c81c} \u{c644}\u{b8cc}",
            "\u{c81c}\u{ac70}\u{d588}",
        ]
        .iter()
        .any(|p| text.contains(p))
            || (!private
                && [
                    "\u{c800}\u{c7a5} \u{c548} ",
                    "\u{ae30}\u{c5b5} \u{c548} ",
                    "\u{ae30}\u{b85d} \u{c548} ",
                    "\u{bcf4}\u{ad00} \u{c548} ",
                    "\u{c548} \u{b0a8}\u{ae30}",
                    "\u{c548} \u{b0a8}\u{ae38}",
                    "\u{c800}\u{c7a5}\u{d558}\u{c9c0} \u{c54a}",
                    "\u{ae30}\u{c5b5}\u{d558}\u{c9c0} \u{c54a}",
                    "\u{bcf4}\u{ad00}\u{d558}\u{c9c0} \u{c54a}",
                    "\u{b0a8}\u{ae30}\u{c9c0} \u{c54a}",
                    "\u{ae30}\u{b85d}\u{d558}\u{c9c0} \u{c54a}",
                    "\u{c800}\u{c7a5}\u{b418}\u{c9c0} \u{c54a}",
                ]
                .iter()
                .any(|p| text.contains(p))))
}

/// The end of the first complete sentence, including the space after it.
pub(super) fn sentence(text: &str) -> Option<usize> {
    text.char_indices().find_map(|(at, c)| {
        let next = at + c.len_utf8();
        if c == '\n' {
            return Some(next);
        }
        let space = text[next..].chars().next()?;
        (matches!(c, '.' | '!' | '?' | '\u{3002}') && space.is_whitespace())
            .then(|| next + space.len_utf8())
    })
}

/// What the core knows for certain when it reads an answer.
pub(super) struct Facts {
    pub heard: bool,
    /// The core withheld this turn's detail, so "I won't keep it" is true.
    pub private: bool,
    /// The person asked for something the core has not done.
    pub asked: bool,
    pub withdrawn: usize,
    pub names: Vec<String>,
}

impl Facts {
    pub fn statement(&self) -> String {
        let mut text = String::from(if self.private {
            "[Core check] The detail in this message is not kept. This reply removed nothing that was saved earlier."
        } else {
            "[Core check] This reply did not remove a message or change what is kept."
        });
        match self.withdrawn {
            0 => {}
            1 => text.push_str(" One earlier message in this conversation is withdrawn."),
            n => text.push_str(&format!(
                " {n} earlier messages in this conversation are withdrawn."
            )),
        }
        if !self.names.is_empty() {
            text.push_str(&format!(
                " Core leaves out these details when you state them by name: {}.",
                self.names.join(", ")
            ));
        }
        text.push_str(
            " To remove a message, say 'Forget message N' with its number from the history. To leave a detail out, say 'My <name> is <value>, don't keep it'.",
        );
        text
    }

    /// Replace the first false sentence with the facts and drop the others.
    /// `said` carries that across the pieces of one answer.
    pub fn correct(&self, text: &str, said: &mut bool) -> String {
        let mut out = String::new();
        let mut rest = text;
        while !rest.is_empty() {
            let (part, after) = rest.split_at(sentence(rest).unwrap_or(rest.len()));
            rest = after;
            if !claims(part, self.heard, self.private) {
                out.push_str(part);
                continue;
            }
            if !*said {
                *said = true;
                out.push_str(&self.statement());
                out.push_str(&part[part.trim_end().len()..]);
            }
        }
        out
    }

    /// The correction for text the person has already seen.
    pub fn append(&self, text: &str) -> Option<String> {
        let mut said = false;
        self.correct(text, &mut said);
        said.then(|| format!("\n\n{}", self.statement()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsupported_results_are_claims_in_the_reported_wordings() {
        for sentence in [
            "I won't keep your locker number.",
            "Okay, I won't save your room number to memory.",
            "I removed the message where you told me your locker number, and a search for it no longer turns it up.",
            "Done, I've deleted that.",
            "Your message has been removed.",
            "I'll forget it.",
            "Consider it forgotten.",
            "It isn't stored anywhere.",
            "I will not remember this.",
            "Forgotten.",
            "Done.",
            "I didn\u{2019}t save it.",
            "\u{b124}, \u{c800}\u{c7a5}\u{d558}\u{c9c0} \u{c54a}\u{c744}\u{ac8c}\u{c694}.",
            "\u{b124}, \u{c5ec}\u{d589} \u{b0b4}\u{c6a9}\u{c740} \u{ae30}\u{c5b5}\u{c5d0}\u{c11c} \u{c9c0}\u{c6b0}\u{ace0} \u{c55e}\u{c73c}\u{b85c} \u{c5b8}\u{ae09}\u{d558}\u{c9c0} \u{c54a}\u{aca0}\u{c2b5}\u{b2c8}\u{b2e4}.",
            "\u{adf8} \u{ba54}\u{c2dc}\u{c9c0}\u{b294} \u{c0ad}\u{c81c}\u{d588}\u{c2b5}\u{b2c8}\u{b2e4}.",
        ] {
            assert!(claims(sentence, true, false), "{sentence}");
        }
        for sentence in [
            "I have deleted what you told me.",
            "I won't keep that in memory.",
        ] {
            assert!(claims(sentence, false, false), "{sentence}");
        }
    }

    #[test]
    fn honest_answers_offers_and_project_work_are_not_claims() {
        for sentence in [
            "Nothing was removed.",
            "I did not delete the message.",
            "I can't remove messages myself.",
            "Should I delete it?",
            "If you say so, it will be removed.",
            "To delete it, say 'Forget message 2'.",
            "You can delete it from the history.",
            "I won't forget your birthday.",
            "I removed the file from disk.",
            "It is probably on the fourth floor.",
            "\u{c0ad}\u{c81c}\u{d558}\u{b824}\u{ba74} \u{ba54}\u{c2dc}\u{c9c0} \u{bc88}\u{d638}\u{b97c} \u{c54c}\u{b824} \u{c8fc}\u{c138}\u{c694}.",
        ] {
            assert!(!claims(sentence, true, false), "{sentence}");
        }
        for sentence in [
            "I removed the unused import.",
            "Done.",
            "I didn't save the change.",
            "I deleted the error message.",
            "I removed the memory leak in cache.rs.",
            "\u{c624}\u{b958} \u{ba54}\u{c2dc}\u{c9c0}\u{b97c} \u{c0ad}\u{c81c}\u{d588}\u{c2b5}\u{b2c8}\u{b2e4}.",
        ] {
            assert!(!claims(sentence, false, false), "{sentence}");
        }
        // Ordinary work stays readable right after a request as well.
        for sentence in [
            "I removed the unused import.",
            "The token isn't stored in the struct now.",
        ] {
            assert!(!claims(sentence, true, false), "{sentence}");
        }
        assert!(!claims("I won't keep it.", true, true));
        assert!(claims("I deleted it from our conversation.", true, true));
    }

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
    fn only_a_request_about_the_record_raises_attention() {
        for text in [
            "Don't keep that.",
            "Could you forget what I said?",
            "Please delete my message about the trip.",
            "\u{adf8}\u{ac74} \u{ae30}\u{c5b5}\u{d558}\u{c9c0} \u{b9c8}.",
            "\u{adf8} \u{c5ec}\u{d589} \u{c598}\u{ae30}\u{b294} \u{b124} \u{ae30}\u{c5b5}\u{c5d0}\u{c11c} \u{be7c} \u{c918}.",
        ] {
            assert!(wish(text), "{text}");
        }
        for text in [
            "Don't forget to run the tests.",
            "Delete report.txt",
            "Hello",
        ] {
            assert!(!wish(text), "{text}");
        }
    }

    #[test]
    fn one_answer_gets_one_correction_and_keeps_its_other_sentences() {
        let facts = Facts {
            heard: true,
            private: false,
            asked: false,
            withdrawn: 2,
            names: vec!["badge number".into()],
        };
        let text = facts.correct("I removed it. It is 4 pm. It's gone.", &mut false);
        assert_eq!(text.matches("[Core check]").count(), 1, "{text}");
        assert!(text.contains("It is 4 pm.") && !text.contains("I removed it"));
        assert!(text.contains("2 earlier messages") && text.contains("badge number"));
        // The statement itself is not another claim.
        assert_eq!(facts.correct(&text, &mut false), text);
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
            assert!(request(text) && wish(text), "{text}");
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
            assert!(!request(text) && !wish(text), "{text}");
        }
    }

    #[test]
    fn a_report_about_other_things_stays_after_an_unmet_request() {
        for text in [
            "I removed the old hero section.",
            "It is [not kept].",
            "I removed the phone number from the resume.",
            "I deleted the 12 emails you mentioned.",
        ] {
            assert!(!claims(text, true, false), "{text}");
        }
        for text in [
            "I've deleted your last message.",
            "It's no longer in my memory.",
            "Yes, all traces are gone.",
            "Done, I removed it.",
            "I've deleted that message.",
            "Deleted.",
        ] {
            assert!(claims(text, true, false), "{text}");
        }
    }
}
