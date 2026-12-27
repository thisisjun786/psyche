// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The durable rule belongs to an owner. Values never reach the journal,
//! including the very first write, nor the engines that read it later.
mod model;
mod words;

use model::Pending;
use psyche_types::Owner;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Write},
    os::unix::fs::DirBuilderExt,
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

    fn load(&self, initialize: bool) -> io::Result<(File, Kinds)> {
        // Lock a stable directory, not the file replaced by publication.
        let root = File::open(self.folder.parent().unwrap())?;
        root.try_lock()?;
        let path = self.folder.join("kinds.json");
        // A missing policy directory is not evidence of first use. Keep
        // the initialization marker alongside it, outside the replaced data.
        let marker = self.folder.with_extension("initialized");
        let kinds = match self.folder.symlink_metadata() {
            Ok(meta)
                if meta.is_dir()
                    && marker.symlink_metadata()?.is_file()
                    && path.symlink_metadata()?.is_file() =>
            {
                serde_json::from_slice(&fs::read(path)?)?
            }
            Err(e) if initialize && e.kind() == io::ErrorKind::NotFound => {
                File::create_new(marker)?.sync_all()?;
                root.sync_all()?;
                fs::DirBuilder::new().mode(0o700).create(&self.folder)?;
                self.publish(&Kinds::new())?;
                root.sync_all()?;
                Kinds::new()
            }
            _ => return Err(io::ErrorKind::InvalidData.into()),
        };
        Ok((root, kinds))
    }

    // User-provided summaries are another durable input. Their contents
    // cannot release a rule or authorize a transient model send.
    pub(crate) fn summary(&self, text: String) -> Result<String, &'static str> {
        let (_lock, mut kinds) = self.load(false).map_err(|_| UNAVAILABLE)?;
        Ok(words::prepare(text, &mut kinds)?.stored)
    }

    fn publish(&self, kinds: &Kinds) -> io::Result<()> {
        let mut file = tempfile::NamedTempFile::new_in(&self.folder)?;
        file.write_all(&serde_json::to_vec(kinds)?)?;
        file.as_file().sync_all()?;
        file.persist(self.folder.join("kinds.json"))?;
        File::open(&self.folder)?.sync_all()
    }

    pub(crate) fn input(
        &self,
        text: String,
        instructions: Option<String>,
    ) -> Result<(String, Option<&'static str>), &'static str> {
        if let Some(instructions) = instructions {
            // Only typed words may establish a rule beside a document.
            // Releasing a rule always requires a standalone instruction.
            self.clear();
            let (_lock, mut kinds) = self.load(false).map_err(|_| UNAVAILABLE)?;
            let mut additions = Kinds::new();
            words::prepare(instructions, &mut additions)?;
            let instructed = !additions.is_empty();
            if !additions.is_subset(&kinds) {
                kinds.extend(additions);
                self.publish(&kinds).map_err(|_| UNAVAILABLE)?;
            }
            let turn = words::prepare(text, &mut kinds)?;
            let notice = if turn.values.is_empty() {
                instructed.then_some(RULE)
            } else {
                Some(
                    "Core omitted the labeled digits from this input. The original file and earlier records are unchanged.",
                )
            };
            Ok((turn.stored, notice))
        } else {
            self.prepare(text)
        }
    }

    fn prepare(&self, text: String) -> Result<(String, Option<&'static str>), &'static str> {
        let (_lock, mut kinds) = self.load(false).map_err(|_| UNAVAILABLE)?;
        let before = kinds.clone();
        let configured = self.hidden.iter().any(|secret| text.contains(secret));
        let mut turn = words::prepare(text, &mut kinds)?;
        if configured && !turn.values.is_empty() {
            return Err("Cannot use a hidden setting in a private answer. Nothing sent.");
        }
        if kinds != before {
            self.publish(&kinds).map_err(|_| UNAVAILABLE)?;
        }
        let mut pending = self.pending.lock().map_err(|_| UNAVAILABLE)?;
        if turn.values.is_empty() {
            *pending = None;
            let notice = if kinds.len() < before.len() {
                Some(RELEASE)
            } else {
                (kinds != before).then_some(RULE)
            };
            Ok((turn.stored, notice))
        } else {
            // The writer can further mask a label (for example a password
            // field). Bind the send to the exact text the model will see.
            let mut mask = psyche_record::StreamingMasker::new(self.hidden.to_vec());
            let mut expected = mask.push(&turn.stored);
            expected.push_str(&mask.finish());
            let stored = std::mem::replace(&mut turn.stored, expected);
            *pending = Some(Pending { turn, send: None });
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
