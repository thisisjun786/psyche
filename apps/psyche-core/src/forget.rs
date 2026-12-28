// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Resolve only a person's instruction against their current journal. Never ask
//! a model to choose the source or to attest that withdrawal succeeded.
use crate::protocol::Event;
use psyche_record::Entries;
use psyche_types::{Entry, SessionKey, SourceRef};
use std::collections::HashSet;

mod files;
mod requested;
pub(crate) use files::Files;
pub(crate) use requested::{Requested, unreachable};

pub(crate) fn confirmed_withdrawals<'a>(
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

pub(crate) enum Target {
    Unclear,
    Sequence(u64),
    Topic(String),
    File(String),
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|s| !s.is_empty())
}

fn topic(description: &str) -> Target {
    let mut terms = words(description).filter(|term| relevant(term));
    let Some(first) = terms.next() else {
        return Target::Unclear;
    };
    if matches!(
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
    ) {
        return Target::Unclear;
    }
    Target::Topic(description.to_owned())
}

pub(crate) fn parse(input: &str) -> Option<Target> {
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
        let subject = subject
            .trim()
            .trim_start_matches("\u{c544}\u{ae4c} ")
            .trim_end_matches(['\u{c744}', '\u{b97c}']);
        let subject = subject
            .strip_suffix(" \u{b9d0}\u{d55c} \u{ba54}\u{c2dc}\u{c9c0}")
            .or_else(|| subject.strip_suffix(" \u{ba54}\u{c2dc}\u{c9c0}"))
            .unwrap_or(subject);
        return Some(topic(subject.trim_start_matches("\u{b0b4} ")));
    }
    if text == "forget" {
        return Some(Target::Unclear);
    }
    let rest = if let Some(rest) = text.strip_prefix("forget ") {
        rest
    } else {
        let rest = text.strip_prefix("delete ")?;
        if !rest.starts_with("what i told you ")
            && !rest.starts_with("the message ")
            && !rest.starts_with("my message ")
        {
            return None;
        }
        rest
    };
    if rest.starts_with("to ") {
        return None;
    }
    // Only the command prefix is ASCII and case-insensitive. Look up the
    // original spelling, even when lowercasing changes the name's byte length.
    let file = rest
        .strip_prefix("the file ")
        .or_else(|| rest.strip_prefix("file "))
        .map(|suffix| input[lower.len() - suffix.len()..].trim());
    if let Some(name) = file
        && name.contains('"')
    {
        // The closing quote must end the command. A condition or second
        // target outside the quotes never authorizes a withdrawal.
        return Some(
            match name.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
                Some(literal) if !literal.is_empty() && !literal.contains('"') => {
                    Target::File(literal.to_owned())
                }
                _ => Target::Unclear,
            },
        );
    }
    if words(rest).any(|word| {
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
    }) {
        return Some(Target::Unclear);
    }
    if let Some(name) = file {
        return Some(if name.is_empty() {
            Target::Unclear
        } else {
            Target::File(name.to_owned())
        });
    }
    for prefix in [
        "the message where i told you ",
        "the message about ",
        "my message about ",
        "what i told you ",
        "what i said about ",
        "the topic ",
        "about ",
    ] {
        if let Some(description) = rest.strip_prefix(prefix) {
            return Some(topic(description));
        }
    }
    if let Some(number) = rest
        .strip_prefix("message ")
        .or_else(|| rest.strip_prefix("the message "))
    {
        return Some(
            number
                .trim_start_matches('#')
                .parse()
                .map_or(Target::Unclear, Target::Sequence),
        );
    }
    Some(topic(rest))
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
pub(crate) struct Requests {
    proposed: Option<(u64, SourceRef)>,
    pub files: Files,
}

pub(crate) enum Resolution {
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
    ) -> Result<(), psyche_runtime::Error> {
        self.proposed = Some((seq, crate::bridge::user_source(key, entries, seq)?));
        Ok(())
    }
    pub fn resolve(
        &mut self,
        text: &str,
        key: &SessionKey,
        read: impl FnOnce() -> Result<Entries, psyche_runtime::Error>,
    ) -> Result<Resolution, psyche_runtime::Error> {
        let pending = self.proposed.take();
        if let Some((seq, source)) = pending {
            match text
                .trim()
                .trim_end_matches(['.', '!'])
                .to_lowercase()
                .as_str()
            {
                "yes" | "yes, forget it" | "\u{b124}" | "\u{c751}" => {
                    if crate::bridge::user_source(key, &read()?, seq)? != source {
                        return Err(psyche_runtime::Error::Invalid(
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
                Target::Unclear => false,
                Target::Sequence(seq) => *seq == item.seq,
                Target::Topic(terms) => describes(terms, &message.text),
                Target::File(name) => self.files.matches(item.seq, name),
            } {
                matches.push(item.seq);
            }
        }
        let proposed = matches.last().copied();
        if let Some(seq) = proposed {
            let source = crate::bridge::user_source(key, &entries, seq)?;
            if matches.len() == 1
                && (matches!(target, Target::Sequence(_)) || !self.files.combined(seq))
            {
                return Ok(Resolution::Withdraw(seq));
            }
            self.proposed = Some((seq, source));
        }
        Ok(Resolution::Ask { matches, proposed })
    }
}

/// `connected` is whether this folder keeps engine records in PostgreSQL.
pub(crate) fn receipt(
    id: u64,
    seq: u64,
    result: Result<(), psyche_runtime::Error>,
    connected: bool,
) -> Event {
    match result {
        Ok(()) => Event::Forgotten {
            id,
            seq,
            scope: format!(
                "Withdrawn from this journal and linked memories. {}{}",
                if connected {
                    "The connected PostgreSQL store confirmed it. "
                } else {
                    ""
                },
                "Independent records and world events remain, and a reply can still describe it in other words. External files, prior deliveries and backup copies are outside this deletion."
            ),
        },
        Err(_) => Event::Error {
            id: Some(id),
            run: None,
            code: "withdrawal_unconfirmed".into(),
            cause: format!(
                "Withdrawal of message {seq} was not confirmed. Some work may be pending. \
                 Check /history before retrying. To finish an interrupted deletion offline, \
                 run 'Forget message {seq}' in this session.{}",
                if connected {
                    " A copy may remain in the connected PostgreSQL store until it confirms the withdrawal."
                } else {
                    ""
                }
            ),
        },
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
