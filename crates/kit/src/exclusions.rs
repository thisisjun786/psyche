// SPDX-License-Identifier: AGPL-3.0-only
//! The durable rule belongs to an owner. Values never reach the journal,
//! including the very first write, nor the engines that read it later.
mod claims;
mod model;
mod policy;
pub use policy::PREVIOUS;
mod refusal;
mod words;

use model::Pending;
use psyche_record::Entries;
use psyche_types::{Entry, Owner};
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use words::{Kind, Kinds, Late, Previous};

const PRIVATE: &str = "Core left this detail out of the record. The provider may receive it for one answer. The rule and your other words remain. Earlier records are unchanged.";
const RULE: &str = "Core will leave this detail out when you state it by name in this sessions folder. Earlier records and files are unchanged.";
const LATE: &str = "Core will leave this detail out from now on. An earlier message still holds it until you withdraw that message.";
const AMBIGUOUS: &str = "Core set the rule for future messages but could not isolate every earlier value. Earlier messages can still be repeated until you withdraw them.";
const UNCLEAR: &str = "Core set no rule, because it cannot tell which words you mean. An earlier message still holds them until you withdraw that message.";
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
    /// Only a complete set of values can protect an answer and its tool calls.
    pub can_conceal: bool,
}

#[derive(Clone)]
pub struct Exclusions {
    folder: PathBuf,
    recovery: Option<(Arc<dyn RuleLog>, String)>,
    hidden: Arc<[String]>,
    pending: Arc<Mutex<Option<Pending>>>,
    talk: Arc<Mutex<Talk>>,
}

/// What this process has heard. Nothing here is written to disk.
#[derive(Default)]
struct Talk {
    /// Answers to read closely after a request to forget or not keep.
    heard: u8,
    /// The latest words asked to forget something and the core did not act.
    asked: bool,
    /// Values an earlier message holds and later answers must not repeat.
    late: Vec<(Kind, String)>,
    /// Recent parent requests and confirmed user withdrawals at send time.
    sends: VecDeque<([u8; 32], usize)>,
}

impl Talk {
    fn values(&self) -> Vec<String> {
        self.late.iter().map(|(_, value)| value.clone()).collect()
    }
}

pub fn owner_id(owner: &Owner) -> String {
    let mut id = Sha256::new();
    for name in [owner.product(), owner.person(), owner.agent()] {
        id.update((name.len() as u64).to_be_bytes());
        id.update(name);
    }
    base16ct::lower::encode_string(&id.finalize())
}

pub fn canonical_rules(bytes: &[u8], hidden: &[String]) -> std::io::Result<String> {
    let kinds: Kinds = serde_json::from_slice(bytes)?;
    if kinds
        .iter()
        .any(|kind| mask(kind.name(), hidden) != kind.name())
    {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    Ok(serde_json::to_string(&kinds)?)
}

fn mask(text: &str, hidden: &[String]) -> String {
    let mut mask = psyche_record::StreamingMasker::new(hidden.to_vec());
    let mut safe = mask.push(text);
    safe.push_str(&mask.finish());
    safe
}

impl Exclusions {
    /// Open the rules of one owner in the folder that holds the sessions.
    ///
    /// # Errors
    /// Refuses to start if the rules cannot be verified.
    pub fn open(dir: &Path, owner: &Owner, hidden: &[String]) -> Result<Self, &'static str> {
        Self::open_with_log(dir, owner, hidden, None)
    }

    pub fn open_with_log(
        dir: &Path,
        owner: &Owner,
        hidden: &[String],
        log: Option<Arc<dyn RuleLog>>,
    ) -> Result<Self, &'static str> {
        let folder = dir.join(format!("exclusions-{}", owner_id(owner)));
        let this = Self {
            folder,
            recovery: log.map(|log| (log, owner_id(owner))),
            hidden: Arc::from(hidden),
            pending: Default::default(),
            talk: Default::default(),
        };
        // Check before revival, even if this invocation supplies no words.
        this.load(true).map_err(|_| UNAVAILABLE)?;
        Ok(this)
    }

    pub fn hidden(&self) -> &[String] {
        &self.hidden
    }

    // User-provided summaries are another durable input. Their contents
    // cannot release a rule or authorize a transient model send.
    pub fn summary(&self, text: String) -> Result<String, &'static str> {
        let (_lock, kinds) = self.load(false).map_err(|_| UNAVAILABLE)?;
        Ok(words::filter(text, &kinds)?.stored)
    }

    pub fn receipt(&self, words: String) -> Option<String> {
        let filtered = self.summary(words).ok()?;
        Some(self.mask(&filtered))
    }

    /// Follow a short exchange such as "Shall I?" and "Yes".
    fn hear(&self, words: &str) {
        if let Ok(mut talk) = self.talk.lock() {
            let text = words.to_lowercase();
            talk.asked = claims::request(words);
            talk.heard = if talk.asked || (claims::wish(words) && !claims::work(&text)) {
                3
            } else if claims::work(&text) {
                0
            } else {
                talk.heard.saturating_sub(1)
            };
        }
    }

    /// The core did what the person asked, so an answer that says so is true.
    pub fn acted(&self) {
        if let Ok(mut talk) = self.talk.lock() {
            talk.asked = false;
            talk.heard = 0;
        }
    }

    /// Reopening a conversation must not lower the attention it had.
    pub fn recall(&self, entries: &Entries) {
        for item in &entries.items {
            if let Entry::Words(message) = &item.event {
                self.hear(&message.text);
                if message.text.contains("[not kept: ") {
                    self.acted();
                }
            }
        }
    }

    fn sending(&self, digest: [u8; 32], withdrawn: usize) -> Result<(), &'static str> {
        let mut talk = self.talk.lock().map_err(|_| UNAVAILABLE)?;
        talk.sends.retain(|(known, _)| *known != digest);
        talk.sends.push_back((digest, withdrawn));
        if talk.sends.len() > 8 {
            talk.sends.pop_front();
        }
        Ok(())
    }

    fn sent(&self, digest: [u8; 32]) -> Result<Option<usize>, &'static str> {
        let talk = self.talk.lock().map_err(|_| UNAVAILABLE)?;
        Ok(talk
            .sends
            .iter()
            .find_map(|(known, withdrawn)| (*known == digest).then_some(*withdrawn)))
    }

    fn facts(&self, private: bool, withdrawn: usize) -> claims::Facts {
        let heard = self.talk.lock().is_ok_and(|talk| talk.heard > 0);
        let names = if heard || private {
            self.load(false)
                .map(|(_, kinds)| kinds.iter().map(|k| k.name().to_owned()).collect())
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        claims::Facts {
            heard: heard || private,
            private,
            asked: !private && self.talk.lock().is_ok_and(|talk| talk.asked),
            withdrawn,
            names,
        }
    }

    fn without(&self, text: &str) -> String {
        self.without_after("", text)
    }

    fn without_after(&self, shown: &str, text: &str) -> String {
        match self.talk.lock() {
            Ok(talk) if !talk.late.is_empty() => {
                words::conceal_after(shown, text, &talk.values(), "")
            }
            _ => text.to_owned(),
        }
    }

    /// A late value can be split between pieces of an answer.
    fn concealing(&self) -> bool {
        self.talk.lock().is_ok_and(|talk| !talk.late.is_empty())
    }

    fn spans_sentences(&self) -> bool {
        self.talk.lock().is_ok_and(|talk| {
            talk.late
                .iter()
                .any(|(_, value)| claims::sentence(value).is_some_and(|end| end < value.len()))
        })
    }

    /// A tool call or reasoning block would record a late value again.
    fn repeats(&self, args: &str) -> bool {
        self.talk
            .lock()
            .is_ok_and(|talk| words::holds(args, &talk.values()))
    }

    /// The person can add "don't keep it" after a turn began. Set the rule at
    /// once, keep the value out of answers that are still being written, and
    /// return the messages that hold it.
    pub fn late(&self, text: &str, entries: &Entries) -> Result<Option<LateNotice>, &'static str> {
        let said = || {
            entries.items.iter().filter_map(|item| match &item.event {
                Entry::Words(message) if !entries.withdrawn.contains(&item.seq) => {
                    Some((item.seq, message.text.as_str()))
                }
                _ => None,
            })
        };
        let kinds = match words::late(text) {
            Late::No => return Ok(None),
            _ if self.pending.lock().map_err(|_| UNAVAILABLE)?.is_some() => return Ok(None),
            Late::Kinds(kinds) => words::resolve(kinds, said().rev().map(|(_, text)| text)),
            Late::Previous(reference) => {
                let Some((seq, before)) = said().next_back() else {
                    return Ok(None);
                };
                match words::previous(before, reference) {
                    Previous::Nothing => return Ok(None),
                    Previous::Kinds(kinds) => kinds,
                    Previous::Unclear => {
                        self.hear(text);
                        self.talk.lock().map_err(|_| UNAVAILABLE)?.asked = false;
                        return Ok(Some(LateNotice {
                            matches: vec![seq],
                            scope: UNCLEAR,
                            can_conceal: false,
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
        let mut can_conceal = true;
        for (seq, text) in said() {
            let mut holds = false;
            for kind in &kinds {
                match words::filter(text.to_owned(), &[kind.clone()].into()) {
                    Ok(turn) => {
                        holds |= !turn.values.is_empty();
                        values.extend(turn.values.into_iter().map(|v| (kind.clone(), v)));
                    }
                    // The message may hold it in a form Core cannot separate.
                    Err(_) => {
                        holds = true;
                        can_conceal = false;
                    }
                }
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
        self.hear(text);
        let mut talk = self.talk.lock().map_err(|_| UNAVAILABLE)?;
        // The person sees the rule and the question about the message itself.
        talk.asked = false;
        talk.late.extend(values);
        Ok(Some(LateNotice {
            matches,
            scope: if can_conceal { LATE } else { AMBIGUOUS },
            can_conceal,
        }))
    }

    fn mask(&self, text: &str) -> String {
        mask(text, &self.hidden)
    }

    /// A name outlives this answer in the stored rule.
    fn store(&self, kinds: &Kinds) -> Result<(), &'static str> {
        if kinds
            .iter()
            .any(|kind| self.mask(kind.name()) != kind.name())
        {
            return Err("Cannot use a protected value as a name. Nothing sent.");
        }
        self.publish(kinds).map_err(|_| UNAVAILABLE)
    }

    pub fn input(
        &self,
        text: String,
        instructions: Option<String>,
        active: bool,
    ) -> Result<(String, Option<&'static str>), &'static str> {
        self.hear(instructions.as_deref().unwrap_or(&text));
        // The bridge serializes arrivals, but the model consumes its private
        // input asynchronously. An ended run can no longer claim that input.
        if active {
            if self.pending.lock().map_err(|_| UNAVAILABLE)?.is_some() {
                return Err(
                    "Private answer pending. Wait for it or stop the run before sending more.",
                );
            }
        } else {
            self.clear();
        }
        if let Some(instructions) = instructions {
            // Only typed words may establish a rule beside a document.
            // Releasing a rule always requires a standalone instruction.
            let (_lock, mut kinds) = self.load(false).map_err(|_| UNAVAILABLE)?;
            let details = words::details(&instructions)?;
            let mut additions = Kinds::new();
            words::prepare(instructions, &mut additions)?;
            let instructed = !additions.is_empty();
            let changed = !additions.is_subset(&kinds);
            kinds.extend(additions);
            let turn = words::filter_with(text, &kinds, &details)?;
            if changed {
                self.store(&kinds)?;
            }
            if changed || !turn.values.is_empty() {
                self.acted();
            }
            let notice = if turn.values.is_empty() {
                instructed.then_some(RULE)
            } else {
                Some(
                    "Core left the named details out of this input. The original file and earlier records are unchanged.",
                )
            };
            Ok((turn.stored, notice))
        } else {
            self.prepare(text, active)
        }
    }

    fn prepare(
        &self,
        text: String,
        active: bool,
    ) -> Result<(String, Option<&'static str>), &'static str> {
        let (_lock, mut kinds) = self.load(false).map_err(|_| UNAVAILABLE)?;
        let before = kinds.clone();
        let configured = self.hidden.iter().any(|secret| text.contains(secret));
        let mut turn = words::prepare(text, &mut kinds)?;
        if active && !turn.values.is_empty() {
            return Err(
                "Wait for the current run to end before stating a detail that is not kept.",
            );
        }
        if configured && !turn.values.is_empty() {
            return Err("Cannot use a hidden setting in a private answer. Nothing sent.");
        }
        // The one-answer adapter adds these values after the runtime has
        // checked the ordinary request. Screen them before staging a send.
        if turn.values.iter().any(|value| self.mask(value) != *value) {
            return Err("Cannot use a protected value in a private answer. Nothing sent.");
        }
        if kinds != before {
            self.store(&kinds)?;
        }
        if kinds != before || !turn.values.is_empty() {
            self.acted();
        }
        if turn.values.is_empty() {
            let notice = if kinds.len() < before.len() {
                let mut talk = self.talk.lock().map_err(|_| UNAVAILABLE)?;
                talk.late.retain(|(kind, _)| kinds.contains(kind));
                Some(RELEASE)
            } else {
                (kinds != before).then_some(RULE)
            };
            Ok((turn.stored, notice))
        } else {
            // The writer can further mask a label (for example a password
            // field). Bind the send to the exact text the model will see.
            let expected = self.mask(&turn.stored);
            let stored = std::mem::replace(&mut turn.stored, expected);
            *self.pending.lock().map_err(|_| UNAVAILABLE)? = Some(Pending { turn, send: None });
            Ok((stored, Some(PRIVATE)))
        }
    }

    pub fn clear(&self) {
        if let Ok(mut pending) = self.pending.lock() {
            *pending = None;
        }
    }
}

#[cfg(test)]
mod tests;
