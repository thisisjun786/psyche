// SPDX-License-Identifier: AGPL-3.0-only
//! Private journal data. Derive paths from verified session identities on
//! both sides. No archive-supplied path is ever opened.
use super::*;
use crate::{
    Sessions,
    erase::{Codes, Copies, Snapshot, scope},
    family::decode_key,
    sessions::decode,
};
use psyche_types::Owner;
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
};

#[derive(serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JournalBackup {
    journal: String,
    title: Option<String>,
}

const INVALID: StoreError = StoreError::Damaged { seq: 1 };

fn read(path: &Path) -> Result<String, StoreError> {
    let meta = path.symlink_metadata().map_err(unsure)?;
    if !meta.is_file() || meta.nlink() != 1 {
        return Err(INVALID);
    }
    let mut file = File::open(path).map_err(unsure)?;
    let opened = file.metadata().map_err(unsure)?;
    if (meta.dev(), meta.ino()) != (opened.dev(), opened.ino()) {
        return Err(INVALID);
    }
    let mut content = String::new();
    file.read_to_string(&mut content).map_err(unsure)?;
    Ok(content)
}

impl JournalBackup {
    /// Derive companion file names from the same identity as the journal.
    pub fn key(&self) -> Result<SessionKey, StoreError> {
        let first = self.journal.lines().next().ok_or(INVALID)?;
        let first: Batch = serde_json::from_str(first).map_err(|_| INVALID)?;
        decode_key(&first.session)
    }

    fn checked(&self) -> Result<Snapshot, StoreError> {
        let key = self.key()?;
        let mut batches = vec![];
        let (lines, torn) = scan(self.journal.as_bytes(), &key, None, Some(&mut batches))?;
        if torn {
            return Err(INVALID);
        }
        Snapshot::new(key, lines, batches)
    }
}

impl Sessions {
    /// The host holds an exclusive lock on the sessions directory through
    /// this read and the capture of its other stores. Never silently drop
    /// uncertain launch evidence or attempt live journal repair here.
    pub fn backup_journals(&self) -> Result<Vec<JournalBackup>, StoreError> {
        let mut journals = vec![];
        for owner in fs::read_dir(&self.root).map_err(unsure)? {
            let owner = owner.map_err(unsure)?;
            let name = owner.file_name();
            if name.len() != 64
                || !name
                    .as_encoded_bytes()
                    .iter()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            {
                continue;
            }
            if !owner.file_type().map_err(unsure)?.is_dir() {
                return Err(INVALID);
            }
            for entry in fs::read_dir(owner.path()).map_err(unsure)? {
                let path = entry.map_err(unsure)?.path();
                if decode(&path).is_none() {
                    continue;
                }
                let title = path.with_extension("title");
                let backup = JournalBackup {
                    journal: read(&path)?,
                    title: match title.symlink_metadata() {
                        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                        _ => Some(read(&title)?),
                    },
                };
                let snapshot = backup.checked()?;
                if self.path(&snapshot.key) != path
                    || !Journal::tails(&path).map_err(unsure)?.is_empty()
                {
                    return Err(INVALID);
                }
                // A rotated credential can match an older public message.
                // Never alter signed journal bytes to make the copy pass.
                if !self.hidden.is_empty() {
                    crate::text::check(&identity(&snapshot.key), &self.hidden, 1)?;
                    for (i, line) in snapshot.lines.iter().enumerate() {
                        crate::text::check_copy(&line.0, &self.hidden, i as u64 + 1)?;
                    }
                }
                if let Some(title) = &backup.title
                    && crate::text::mask_input(title, &self.hidden) != *title
                {
                    return Err(INVALID);
                }
                journals.push(backup);
            }
        }
        Ok(journals)
    }

    /// Restore to an empty private stage. Sweep all copies for one owner
    /// together, exactly as the live eraser does, before writing any of them.
    pub fn restore_journals(
        &self,
        journals: Vec<JournalBackup>,
        fallen: &HashSet<String>,
    ) -> Result<(), StoreError> {
        let mut owners = BTreeMap::<Owner, Vec<_>>::new();
        for journal in journals {
            let snapshot = journal.checked()?;
            owners
                .entry(snapshot.key.owner.clone())
                .or_default()
                .push((snapshot, journal));
        }
        for (owner, mut group) in owners {
            let mut copies = Copies::default();
            let mut codes = Codes::new();
            for (snapshot, _) in &mut group {
                snapshot.collect(fallen, &mut copies, &mut codes)?;
            }
            let all: Vec<_> = group.iter().map(|(s, _)| s).collect();
            let scopes = scope(&all, &copies, &codes);
            let dir = self.root.join(crate::sessions::owner_id(&owner));
            fs::DirBuilder::new()
                .mode(0o700)
                .create(&dir)
                .map_err(unsure)?;
            for ((mut snapshot, backup), copies) in group.into_iter().zip(scopes) {
                let path = self.path(&snapshot.key);
                let mut file = new_file(&path)?;
                if snapshot.rewrite(&copies, false)? {
                    snapshot.write_batches(&mut file)?;
                } else {
                    file.write_all(backup.journal.as_bytes()).map_err(unsure)?;
                }
                file.sync_all().map_err(unsure)?;
                if let Some(mut title) = backup.title {
                    copies.redact_reply(&mut title);
                    let mut file = new_file(&path.with_extension("title"))?;
                    file.write_all(title.as_bytes()).map_err(unsure)?;
                    file.sync_all().map_err(unsure)?;
                }
            }
            File::open(dir).and_then(|d| d.sync_all()).map_err(unsure)?;
        }
        File::open(&self.root)
            .and_then(|d| d.sync_all())
            .map_err(unsure)
    }
}

fn new_file(path: &Path) -> Result<File, StoreError> {
    File::options()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)
        .map_err(unsure)
}
