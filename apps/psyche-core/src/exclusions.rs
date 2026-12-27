// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The durable rule belongs to an owner. Values never reach the journal,
//! including the very first write, nor the engines that read it later.
mod model;
mod policy;
mod words;

use model::Pending;
use psyche_types::Owner;
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use words::Kinds;

const PRIVATE: &str = "Core omitted the labeled digits from this message. The provider may receive them for one answer. The rule and other words remain. Earlier records are unchanged.";
const RULE: &str = "Core will omit matching labeled numbers in this sessions folder. Earlier records and files are unchanged.";
const RELEASE: &str =
    "Core released this rule for future messages. Earlier values were not restored.";
const UNAVAILABLE: &str = "Cannot verify exclusions. Nothing sent. Check the sessions folder.";

#[derive(Clone)]
pub(crate) struct Exclusions {
    folder: PathBuf,
    hidden: Arc<[String]>,
    pending: Arc<Mutex<Option<Pending>>>,
}

impl Exclusions {
    pub(crate) fn open(dir: &Path, owner: &Owner, hidden: &[String]) -> Result<Self, &'static str> {
        let mut id = Sha256::new();
        for name in [owner.product(), owner.person(), owner.agent()] {
            id.update((name.len() as u64).to_be_bytes());
            id.update(name);
        }
        let folder = dir.join(format!(
            "exclusions-{}",
            base16ct::lower::encode_string(&id.finalize())
        ));
        let this = Self {
            folder,
            hidden: Arc::from(hidden),
            pending: Default::default(),
        };
        // Check before revival, even if this invocation supplies no words.
        this.load(true).map_err(|_| UNAVAILABLE)?;
        Ok(this)
    }

    pub(crate) fn hidden(&self) -> &[String] {
        &self.hidden
    }

    // User-provided summaries are another durable input. Their contents
    // cannot release a rule or authorize a transient model send.
    pub(crate) fn summary(&self, text: String) -> Result<String, &'static str> {
        let (_lock, kinds) = self.load(false).map_err(|_| UNAVAILABLE)?;
        Ok(words::filter(text, &kinds)?.stored)
    }

    pub(crate) fn receipt(&self, words: String) -> Option<String> {
        let filtered = self.summary(words).ok()?;
        Some(self.mask(&filtered))
    }

    fn mask(&self, text: &str) -> String {
        let mut mask = psyche_record::StreamingMasker::new(self.hidden.to_vec());
        let mut safe = mask.push(text);
        safe.push_str(&mask.finish());
        safe
    }

    pub(crate) fn input(
        &self,
        text: String,
        instructions: Option<String>,
        active: bool,
    ) -> Result<(String, Option<&'static str>), &'static str> {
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
            let mut additions = Kinds::new();
            words::prepare(instructions, &mut additions)?;
            let instructed = !additions.is_empty();
            let changed = !additions.is_subset(&kinds);
            kinds.extend(additions);
            let turn = words::filter(text, &kinds)?;
            if changed {
                self.publish(&kinds).map_err(|_| UNAVAILABLE)?;
            }
            let notice = if turn.values.is_empty() {
                instructed.then_some(RULE)
            } else {
                Some(
                    "Core omitted the labeled digits from this input. The original file and earlier records are unchanged.",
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
            return Err("Wait for the current run to end before sending a private number.");
        }
        if configured && !turn.values.is_empty() {
            return Err("Cannot use a hidden setting in a private answer. Nothing sent.");
        }
        // The one-answer adapter adds these digits after the runtime has
        // checked the ordinary request. Screen them before staging a send.
        if !turn.values.is_empty() {
            let values = turn.values.join(", ");
            if self.mask(&values) != values {
                return Err("Cannot use a protected number in a private answer. Nothing sent.");
            }
        }
        if kinds != before {
            self.publish(&kinds).map_err(|_| UNAVAILABLE)?;
        }
        if turn.values.is_empty() {
            let notice = if kinds.len() < before.len() {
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

    pub(crate) fn clear(&self) {
        if let Ok(mut pending) = self.pending.lock() {
            *pending = None;
        }
    }
}

#[cfg(test)]
mod tests;
