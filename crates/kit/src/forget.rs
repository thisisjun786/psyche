// SPDX-License-Identifier: AGPL-3.0-only
//! Resolve only a person's instruction against their current journal. Never ask
//! a model to choose the source or to attest that withdrawal succeeded.
use psys_session_journal::Entries;
use psys_types::{Entry, SessionKey, SourceRef};
use std::collections::HashSet;

mod files;
mod requested;
pub use files::{Files, Part};
pub use requested::{Requested, numbers};

pub fn confirmed_withdrawals<'a>(
    key: &'a SessionKey,
    entries: &'a Entries,
) -> impl Iterator<Item = u64> + 'a {
    // Entries also hides unconfirmable copies. Only an explicit withdrawal
    // of the original user line counts, even after a fork or shortening.
    let confirmed: HashSet<_> = entries
        .items
        .iter()
        .filter_map(|item| match &item.event {
            Entry::Withdrawn { source } => Some(source),
            _ => None,
        })
        .collect();
    entries
        .items
        .iter()
        .filter(|item| {
            matches!(item.event, Entry::Words(_)) && entries.withdrawn.contains(&item.seq)
        })
        .filter(move |item| {
            confirmed.contains(&crate::evidence::source(key, item, &entries.origins))
        })
        .map(|item| item.seq)
}

/// One message of the person that still stands.
///
/// # Errors
/// Fails if the line is not the person's or was withdrawn.
pub fn user_source(
    key: &SessionKey,
    entries: &Entries,
    seq: u64,
) -> Result<SourceRef, psys_runtime::Error> {
    let item = entries
        .items
        .iter()
        .find(|item| item.seq == seq)
        .filter(|item| matches!(item.event, Entry::Words(_)) && !entries.withdrawn.contains(&seq))
        .ok_or(psys_runtime::Error::Invalid("User message unavailable."))?;
    Ok(crate::evidence::source(key, item, &entries.origins))
}

/// What an explicit request names.
#[derive(Debug, PartialEq, Eq)]
pub enum Target {
    Sequence(u64),
    Topic(String),
    File(String),
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|s| !s.is_empty())
}

/// What was said, if this names it and asks for nothing else. "Forget what I
/// said about Redis, use Postgres" is work for the model.
fn topic(description: &str) -> Option<Target> {
    // Text in quotes repeats a message and can hold anything.
    let outside: Vec<_> = description.split('"').step_by(2).collect();
    let more = outside.iter().any(|part| {
        part.contains([',', ';', ':', '\u{2013}', '\u{2014}'])
            || [". ", "! ", "? ", " - "]
                .iter()
                .any(|end| part.contains(end))
            || words(part).any(|word| {
                matches!(
                    word,
                    "except"
                        | "unless"
                        | "if"
                        | "not"
                        | "tomorrow"
                        | "later"
                        | "future"
                        | "never"
                        | "instead"
                        | "but"
                        | "and"
                        | "or"
                )
            })
    });
    let first = words(description).find(|term| relevant(term))?;
    let vague = matches!(
        first,
        "it" | "that"
            | "this"
            | "them"
            | "everything"
            | "all"
            | "something"
            | "last"
            | "previous"
            | "message"
            | "messages"
            | "detail"
            | "anything"
            | "to"
    );
    (!more && !vague).then(|| Target::Topic(description.to_owned()))
}

/// A request to erase a message, which has to name the message, what the person
/// said in one, or a file. Everything else goes to the model: "Forget the cache"
/// drops an idea and "Forget it" changes the subject. The model can delete
/// messages itself when the conversation asks for that.
pub fn parse(input: &str) -> Option<Target> {
    let input = input.trim().trim_end_matches(['.', '!', '?']).trim();
    if input.is_empty() || input.contains(['\r', '\n']) {
        return None;
    }
    let lower = input.to_lowercase();
    let text = lower.strip_prefix("please ").unwrap_or(&lower);
    let text = text
        .strip_prefix("could you ")
        .or_else(|| text.strip_prefix("can you "))
        .unwrap_or(text);
    let text = text.strip_prefix("please ").unwrap_or(text);
    if let Some(subject) = text
        .strip_suffix("\u{c78a}\u{c5b4}\u{c918}")
        .or_else(|| text.strip_suffix("\u{c78a}\u{c5b4} \u{c918}"))
    {
        // "the message that said X". An error message is no message of the person.
        let subject = subject
            .trim()
            .trim_start_matches("\u{c544}\u{ae4c} ")
            .trim_start_matches("\u{b0b4} ")
            .trim_end_matches(['\u{c744}', '\u{b97c}'])
            .strip_suffix(" \u{b9d0}\u{d55c} \u{ba54}\u{c2dc}\u{c9c0}")?;
        return topic(subject);
    }
    let (forgets, rest) = match text.strip_prefix("forget ") {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix("delete ")?),
    };
    for prefix in [
        "the message where i told you ",
        "my message about ",
        "what i told you ",
        "what i said about ",
    ] {
        if let Some(description) = rest.strip_prefix(prefix) {
            return topic(description);
        }
    }
    let number = rest.strip_prefix("the ").unwrap_or(rest);
    if let Some(number) = number.strip_prefix("message ")
        && let Ok(seq) = number.trim_start_matches('#').parse()
    {
        return Some(Target::Sequence(seq));
    }
    // A program has files and messages to delete as well.
    if !forgets {
        return None;
    }
    if let Some(description) = rest.strip_prefix("the message about ") {
        return topic(description);
    }
    // Only the command prefix is ASCII and case-insensitive. Look up the
    // original spelling, even when lowercasing changes the name's byte length.
    let file = rest
        .strip_prefix("the file ")
        .or_else(|| rest.strip_prefix("file "))?;
    let name = input[lower.len() - file.len()..].trim();
    let name = match name.strip_prefix('"') {
        // The closing quote must end the command. A condition or second
        // target outside the quotes never authorizes a withdrawal.
        Some(quoted) => quoted.strip_suffix('"')?,
        None => name,
    };
    (!name.is_empty() && !name.contains('"')).then(|| Target::File(name.to_owned()))
}

fn relevant(term: &str) -> bool {
    !matches!(term, "my" | "the" | "at" | "a" | "about")
}

fn describes(description: &str, text: &str) -> bool {
    let lower = text.to_lowercase();
    let mut terms: Vec<_> = words(description).filter(|term| relevant(term)).collect();
    if terms.is_empty() || terms.len() > 24 {
        return false;
    }
    // Word boundaries prevent "lock" from selecting "locker". A Korean
    // particle may follow the last noun without a space.
    for word in words(&lower) {
        terms.retain(|term| {
            word != *term
                && !word.strip_prefix(term).is_some_and(|tail| {
                    matches!(
                        tail,
                        "\u{b294}"
                            | "\u{c740}"
                            | "\u{ac00}"
                            | "\u{c774}"
                            | "\u{b97c}"
                            | "\u{c744}"
                            | "\u{c5d0}"
                            | "\u{c57c}"
                    )
                })
        });
        if terms.is_empty() {
            return true;
        }
    }
    false
}

#[derive(Default)]
pub struct Requests {
    proposed: Option<(u64, SourceRef)>,
    pub files: Files,
}

pub enum Resolution {
    Ask {
        matches: Vec<u64>,
        proposed: Option<u64>,
    },
    Cancel,
    Withdraw(u64),
    Ordinary,
}

impl Requests {
    pub fn clear(&mut self) {
        self.proposed = None;
    }
    /// Ask about a message that an exclusion named after it was stored.
    pub fn propose(
        &mut self,
        key: &SessionKey,
        entries: &Entries,
        seq: u64,
    ) -> Result<(), psys_runtime::Error> {
        self.proposed = Some((seq, user_source(key, entries, seq)?));
        Ok(())
    }
    pub fn resolve(
        &mut self,
        text: &str,
        key: &SessionKey,
        read: impl FnOnce() -> Result<Entries, psys_runtime::Error>,
    ) -> Result<Resolution, psys_runtime::Error> {
        let pending = self.proposed.take();
        if let Some((seq, source)) = pending {
            match text
                .trim()
                .trim_end_matches(['.', '!'])
                .to_lowercase()
                .as_str()
            {
                "yes" | "yes, forget it" | "\u{b124}" | "\u{c751}" => {
                    if user_source(key, &read()?, seq)? != source {
                        return Err(psys_runtime::Error::Invalid(
                            "The proposed message changed. Please ask again.",
                        ));
                    }
                    return Ok(Resolution::Withdraw(seq));
                }
                "no" | "cancel" | "\u{c544}\u{b2c8}" | "\u{c544}\u{b2c8}\u{c694}" => {
                    return Ok(Resolution::Cancel);
                }
                _ => {}
            }
        }
        let Some(target) = parse(text) else {
            return Ok(Resolution::Ordinary);
        };
        let entries = read()?;
        let mut matches = Vec::new();
        for item in &entries.items {
            let Entry::Words(message) = &item.event else {
                continue;
            };
            if entries.withdrawn.contains(&item.seq) {
                continue;
            }
            if match &target {
                Target::Sequence(seq) => *seq == item.seq,
                Target::Topic(terms) => describes(terms, &message.text),
                Target::File(name) => self.files.matches(item.seq, name),
            } {
                matches.push(item.seq);
            }
        }
        // "Forget the file main.rs" can also mean to leave that file alone. So it
        // is about a message only if the person gave the file, and it asks first.
        let file = matches!(target, Target::File(_));
        if file && matches.is_empty() {
            return Ok(Resolution::Ordinary);
        }
        let proposed = matches.last().copied();
        if let Some(seq) = proposed {
            let source = user_source(key, &entries, seq)?;
            if matches.len() == 1
                && !file
                && (matches!(target, Target::Sequence(_)) || !self.files.combined(seq))
            {
                return Ok(Resolution::Withdraw(seq));
            }
            self.proposed = Some((seq, source));
        }
        Ok(Resolution::Ask { matches, proposed })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_future_policy_negation_and_quotations_are_not_authority() {
        for phrase in [
            "I forgot my locker number.",
            "Did you forget my locker number?",
            "Don't forget my locker number.",
            "Do not keep my locker number.",
            "Please remember to forget my locker number tomorrow.",
            "She said, ‘Forget my locker number.’",
            "\"Forget my locker number.\"",
            "Forget to call me",
            "Delete report.txt",
        ] {
            assert!(parse(phrase).is_none(), "{phrase}");
        }
    }

    #[test]
    fn everyday_sentences_that_say_forget_are_no_request_to_erase() {
        for phrase in [
            "Forget",
            "Forget it.",
            "Forget that.",
            "Forget everything.",
            "Forget the cache.",
            "Forget my last idea.",
            "Forget my locker number.",
            "Forget about the cache.",
            "Forget about the tests for now, just fix the build",
            "Forget the topic branch.",
            "Please forget the retry logic!",
            "Can you forget the cache and use Redis instead?",
            "Forget the message queue.",
            "Forget message brokers.",
            "Forget the message format, use JSON.",
            "Forget message 3 and answer the other one.",
            "Forget what I said.",
            "Forget what I said about Redis, use Postgres.",
            "Forget what I said about Redis and use Postgres.",
            "Forget what I said about Redis. Use Postgres",
            "Delete the message queue.",
            "Delete the message about the failed login from the page.",
            "Delete the file report.txt.",
            r#"Forget file "a.txt" and "b.txt""#,
            // "Forget the cache", "forget the error message".
            "\u{ce90}\u{c2dc}\u{b294} \u{c78a}\u{c5b4}\u{c918}.",
            "\u{c5d0}\u{b7ec} \u{ba54}\u{c2dc}\u{c9c0} \u{c78a}\u{c5b4}\u{c918}.",
        ] {
            assert_eq!(parse(phrase), None, "{phrase}");
        }
    }

    #[test]
    fn a_request_that_names_the_message_is_read_exactly() {
        for (phrase, target) in [
            ("Forget message 17.", Target::Sequence(17)),
            ("Please delete the message #4", Target::Sequence(4)),
            (
                "Forget the message about my gate code.",
                Target::Topic("my gate code".into()),
            ),
            (
                r#"Forget what I told you "Tea, and cake.""#,
                Target::Topic(r#""tea, and cake.""#.into()),
            ),
            ("forget the file Plan.PDF", Target::File("Plan.PDF".into())),
            (
                r#"Forget file "this and that.txt"."#,
                Target::File("this and that.txt".into()),
            ),
        ] {
            assert_eq!(parse(phrase), Some(target), "{phrase}");
        }
    }

    #[test]
    fn descriptions_match_whole_words_in_person_messages() {
        for (instruction, message) in [
            (
                "Forget the message where I told you my gym locker code.",
                "My gym locker code is 5422.",
            ),
            (
                "Please delete what I told you about the wifi password at my cabin.",
                "The cabin wifi password was changed.",
            ),
            (
                "\u{c544}\u{ae4c} \u{c790}\u{c804}\u{ac70} \u{c790}\u{bb3c}\u{c1e0} \u{bc88}\u{d638} \u{b9d0}\u{d55c} \u{ba54}\u{c2dc}\u{c9c0} \u{c78a}\u{c5b4}\u{c918}.",
                "\u{b0b4} \u{c790}\u{c804}\u{ac70} \u{c790}\u{bb3c}\u{c1e0} \u{bc88}\u{d638}\u{b294} 4422\u{c57c}.",
            ),
            (
                "Forget what I told you about the audition.",
                "I failed the audition.",
            ),
        ] {
            let Some(Target::Topic(description)) = parse(instruction) else {
                panic!("{instruction}")
            };
            assert!(describes(&description, message));
        }
        assert!(!describes("locker", "My lockers are green."));
    }
}
