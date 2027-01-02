// SPDX-License-Identifier: AGPL-3.0-only
//! The durable rule belongs to an owner. A value it names stays out of the
//! recorded messages and answers from the very first write, and so out of the
//! engines that read them later. An ambiguous exclusion stops that input before
//! it enters the run. A call that needs a clearly identified value runs,
//! and the journal holds it as it ran.
mod claims;
mod model;
mod policy;
pub use policy::PREVIOUS;
mod refusal;
mod words;

use model::Sent;
use psys_session_journal::Entries;
use psys_types::{Entry, Owner};
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use words::{Echo, Kind, Kinds, Late, Previous, Turn};

const PRIVATE: &str = "Core left this detail out of the record. The provider may receive it for this turn. Tools stay available, and a call that uses the detail is recorded as it ran. Earlier records are unchanged.";
const PARTLY: &str = "Core left out what it could tell apart and recorded your other words as written. The provider may receive all of it for this turn. Say 'Forget message N' to remove a message.";
const RULE: &str = "Core will leave this detail out when you state it by name in this sessions folder. Earlier records and files are unchanged.";
const LATE: &str = "Core will leave this detail out from now on. An earlier message still holds it until you withdraw that message.";
const AMBIGUOUS: &str = "Core set the rule for future messages but could not isolate every earlier value. Earlier messages can still be repeated until you withdraw them.";
const UNCLEAR: &str = "Core set no rule, because it cannot tell which words you mean. An earlier message still holds them until you withdraw that message.";
const HELD: &str = "Core could not tell which detail to leave out. Nothing recorded or sent. Name one detail at a time, for example: My room number is 123, don't keep it.";
const UNMET: &str = "Core removed nothing and recorded this message as written. To remove a message, say 'Forget message N'. To leave a detail out, say 'My <name> is <value>, don't keep it'.";
const RELEASE: &str =
    "Core released this rule for future messages. Earlier values were not restored.";
const UNAVAILABLE: &str = "Cannot verify exclusions. Nothing sent. Check the sessions folder.";

/// Rules also kept outside the sessions folder, for example beside a database
/// that a backup restores. A rule changes only once this has recorded it.
pub trait RuleLog: Send + Sync {
    /// The last recorded rules of this owner, or `None` before the first change.
    ///
    /// # Errors
    /// Fails if the log cannot tell. The folder then stays closed.
    fn rules(&self, owner: &str) -> std::io::Result<Option<String>>;

    /// # Errors
    /// Fails unless the rules are durable.
    fn record(&self, owner: &str, rules: &str) -> std::io::Result<()>;
}

pub struct LateNotice {
    pub matches: Vec<u64>,
    pub scope: &'static str,
    /// Always true. A detail that Core cannot isolate never stops an answer.
    pub can_conceal: bool,
    /// The message also asks for something else, so it still goes to the model
    /// and no question takes its place.
    pub deliver: bool,
}

#[derive(Clone)]
pub struct Exclusions {
    folder: PathBuf,
    recovery: Option<(Arc<dyn RuleLog>, String)>,
    /// Messages of the current run that the model reads with their values.
    pending: Arc<Mutex<Vec<Turn>>>,
    /// Values that an earlier message holds and later answers must not record.
    late: Arc<Mutex<Vec<(Kind, Echo)>>>,
    /// Recent requests of the parent conversation.
    sends: Arc<Mutex<VecDeque<Sent>>>,
}

pub fn owner_id(owner: &Owner) -> String {
    let mut id = Sha256::new();
    for name in [owner.product(), owner.person(), owner.agent()] {
        id.update((name.len() as u64).to_be_bytes());
        id.update(name);
    }
    base16ct::lower::encode_string(&id.finalize())
}

pub fn canonical_rules(bytes: &[u8]) -> std::io::Result<String> {
    let kinds: Kinds = serde_json::from_slice(bytes)?;
    Ok(serde_json::to_string(&kinds)?)
}

impl Exclusions {
    /// Open the rules of one owner in the folder that holds the sessions.
    /// `_hidden` remains for existing products and has no effect.
    ///
    /// # Errors
    /// Refuses to start if the rules cannot be verified.
    pub fn open(dir: &Path, owner: &Owner, _hidden: &[String]) -> Result<Self, &'static str> {
        Self::open_with_log(dir, owner, None)
    }

    pub fn open_with_log(
        dir: &Path,
        owner: &Owner,
        log: Option<Arc<dyn RuleLog>>,
    ) -> Result<Self, &'static str> {
        let folder = dir.join(format!("exclusions-{}", owner_id(owner)));
        let this = Self {
            folder,
            recovery: log.map(|log| (log, owner_id(owner))),
            pending: Default::default(),
            late: Default::default(),
            sends: Default::default(),
        };
        // Check before revival, even if this invocation supplies no words.
        this.load(true).map_err(|_| UNAVAILABLE)?;
        Ok(this)
    }

    // User-provided summaries are another durable input. Their contents
    // cannot release a rule or authorize a transient model send.
    pub fn summary(&self, text: String) -> Result<String, &'static str> {
        let (_lock, kinds) = self.load(false).map_err(|_| UNAVAILABLE)?;
        Ok(words::filter(text, &kinds).stored)
    }

    pub fn receipt(&self, words: String) -> Option<String> {
        self.summary(words).ok()
    }

    /// Kept for cores that report an action here. An answer is no longer read
    /// against what the person asked.
    pub fn acted(&self) {}

    /// Kept for cores that pass a reopened conversation. The rules and the
    /// notices need nothing from it.
    pub fn recall(&self, _entries: &Entries) {}

    /// Whether these words can mean a detail of an earlier message. Only then
    /// does [`late`](Self::late) need the conversation, so ask this first and
    /// leave a long journal alone for every other message.
    #[must_use]
    pub fn looks_back(text: &str) -> bool {
        !matches!(words::late(text), Late::No)
    }

    /// The person can add "don't keep it" after a turn began. Set the rule at
    /// once, keep the value out of the record of answers that are still being
    /// written, and return the messages that hold it.
    pub fn late(&self, text: &str, entries: &Entries) -> Result<Option<LateNotice>, &'static str> {
        let said = || {
            entries.items.iter().filter_map(|item| match &item.event {
                Entry::Words(message) if !entries.withdrawn.contains(&item.seq) => {
                    Some((item.seq, message.text.as_str()))
                }
                _ => None,
            })
        };
        let deliver = words::mixed(text);
        let kinds = match words::late(text) {
            Late::No => return Ok(None),
            Late::Kinds(kinds) => words::resolve(kinds, said().rev().map(|(_, text)| text)),
            Late::Previous(reference) => {
                let Some((seq, before)) = said().next_back() else {
                    return Ok(None);
                };
                match words::previous(before, reference) {
                    Previous::Nothing => return Ok(None),
                    Previous::Kinds(kinds) => kinds,
                    Previous::Unclear => {
                        return Ok(Some(LateNotice {
                            matches: vec![seq],
                            scope: UNCLEAR,
                            can_conceal: true,
                            deliver,
                        }));
                    }
                }
            }
        };
        if kinds.is_empty() {
            return Ok(None);
        }
        let mut matches = Vec::new();
        let mut values = Vec::new();
        let mut unsure = false;
        for (seq, text) in said() {
            let mut holds = false;
            for kind in &kinds {
                let turn = words::filter(text.to_owned(), &[kind.clone()].into());
                // Digits near a name, as in "the password field has 2 bugs",
                // do not show that the message holds the detail.
                if turn.kinds.is_empty() {
                    continue;
                }
                holds = true;
                unsure |= turn.unsure;
                values.extend(turn.echoes.into_iter().map(|v| (kind.clone(), v)));
            }
            if holds {
                matches.push(seq);
            }
        }
        if matches.is_empty() {
            return Ok(None);
        }
        {
            let (_lock, mut rules) = self.load(false).map_err(|_| UNAVAILABLE)?;
            if !kinds.is_subset(&rules) {
                rules.extend(kinds);
                self.store(&rules)?;
            }
        }
        self.late.lock().map_err(|_| UNAVAILABLE)?.extend(values);
        Ok(Some(LateNotice {
            matches,
            scope: if unsure { AMBIGUOUS } else { LATE },
            can_conceal: true,
            deliver,
        }))
    }

    /// A name outlives this answer in the stored rule.
    fn store(&self, kinds: &Kinds) -> Result<(), &'static str> {
        self.publish(kinds).map_err(|_| UNAVAILABLE)
    }

    /// The text to record, and what Core did about a detail in it.
    ///
    /// # Errors
    /// If an exclusion is unclear or the stored rules cannot be read or changed.
    pub fn input(
        &self,
        text: String,
        instructions: Option<String>,
        active: bool,
    ) -> Result<(String, Option<&'static str>), &'static str> {
        // Words can join a run that is still using an earlier detail.
        if !active {
            self.clear();
        }
        let (_lock, mut kinds) = self.load(false).map_err(|_| UNAVAILABLE)?;
        let before = kinds.clone();
        let Some(instructions) = instructions else {
            let unmet = claims::unmet(&text);
            let earlier = self.echoes()?;
            let mut turn = match words::prepare(text.clone(), &mut kinds) {
                Ok(turn) => turn,
                // Holding back "My code is slow. Don't keep it." protects nothing.
                Err(_) if !words::concrete(&text) => words::filter(text.clone(), &kinds),
                Err(_) => return Err(HELD),
            };
            if kinds != before {
                self.store(&kinds)?;
            }
            // Words that join the run can repeat its detail without the name.
            if !words::filter_with(turn.stored.clone(), &Kinds::new(), &earlier)
                .values
                .is_empty()
            {
                let details = [earlier.as_slice(), &turn.values].concat();
                let echoes = turn.echoes;
                turn = words::filter_with(text, &kinds, &details);
                // The earlier messages already hold the others.
                turn.echoes = echoes;
            }
            if kinds.len() < before.len() {
                let mut late = self.late.lock().map_err(|_| UNAVAILABLE)?;
                late.retain(|(kind, _)| kinds.contains(kind));
                let stored = turn.stored.clone();
                self.join(turn)?;
                return Ok((stored, Some(RELEASE)));
            }
            let stored = turn.stored.clone();
            let notice = if turn.values.is_empty() {
                let rule = (kinds != before).then_some(RULE);
                rule.or(unmet.then_some(UNMET))
            } else {
                Some(if turn.unsure { PARTLY } else { PRIVATE })
            };
            self.join(turn)?;
            return Ok((stored, notice));
        };
        // Only typed words may establish a rule beside a document.
        // Releasing a rule always requires a standalone instruction.
        let unmet = claims::unmet(&instructions);
        let mut additions = Kinds::new();
        let read = words::details(&instructions).and_then(|details| {
            words::prepare(instructions.clone(), &mut additions).and(Ok(details))
        });
        let details = match read {
            Ok(details) => details,
            Err(_) if !words::concrete(&instructions) => Vec::new(),
            Err(_) => return Err(HELD),
        };
        let instructed = !additions.is_empty();
        kinds.extend(additions);
        let turn = words::filter_with(text, &kinds, &details);
        if kinds != before {
            self.store(&kinds)?;
        }
        let notice = if !turn.values.is_empty() {
            Some(
                "Core left the named details out of this input. The original file and earlier records are unchanged.",
            )
        } else if instructed {
            Some(RULE)
        } else {
            unmet.then_some(UNMET)
        };
        let stored = turn.stored.clone();
        self.join(Turn::whole(stored.clone()))?;
        Ok((stored, notice))
    }

    /// The text to record of words that somebody else wrote, such as a forwarded
    /// message. The rules in force hold for it, and nothing in it changes one.
    ///
    /// # Errors
    /// If the stored rules cannot be read.
    pub fn relayed(
        &self,
        text: String,
        active: bool,
    ) -> Result<(String, Option<&'static str>), &'static str> {
        if !active {
            self.clear();
        }
        let (_lock, kinds) = self.load(false).map_err(|_| UNAVAILABLE)?;
        let turn = words::filter_with(text, &kinds, &self.echoes()?);
        let stored = turn.stored.clone();
        let notice =
            (!turn.values.is_empty()).then_some(if turn.unsure { PARTLY } else { PRIVATE });
        self.join(turn)?;
        Ok((stored, notice))
    }

    /// What the messages of the current run asked not to record.
    fn echoes(&self) -> Result<Vec<String>, &'static str> {
        let pending = self.pending.lock().map_err(|_| UNAVAILABLE)?;
        Ok(pending
            .iter()
            .flat_map(|t| &t.echoes)
            .map(|e| e.text.clone())
            .collect())
    }

    /// Remember a message that holds a detail, and the ones that follow it, so
    /// that a request ending in any of them still gets the detail.
    fn join(&self, turn: Turn) -> Result<(), &'static str> {
        let mut pending = self.pending.lock().map_err(|_| UNAVAILABLE)?;
        if !turn.values.is_empty() || !pending.is_empty() {
            pending.push(turn);
        }
        Ok(())
    }

    /// Name the message that the last [`input`](Self::input) became.
    pub fn sent(&self, message: u64) {
        if let Ok(mut pending) = self.pending.lock()
            && let Some(turn) = pending.last_mut()
        {
            turn.message.get_or_insert(message);
        }
    }

    /// Forget the detail of one message that the model never got, or of the
    /// last one if it was not [`sent`](Self::sent). The run keeps the others.
    pub fn take_back(&self, message: Option<u64>) {
        if let Ok(mut pending) = self.pending.lock() {
            pending.retain(|turn| turn.message != message);
        }
    }

    /// Forget the values that the current run could still use.
    pub fn clear(&self) {
        if let Ok(mut pending) = self.pending.lock() {
            pending.clear();
        }
    }
}

#[cfg(test)]
mod tests;
