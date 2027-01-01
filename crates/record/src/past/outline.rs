// SPDX-License-Identifier: AGPL-3.0-only
//! Which lines exist and which are lost depends on every journal of the owner, but never on
//! the words in them. Keep each journal without its words until its file changes.
use super::visible;
use crate::{Sessions, journals::Edition};
use psys_outlets::store::StoreError;
use psys_types::*;
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, PoisonError},
};

/// What `Past` needs of one journal.
#[derive(Clone)]
pub(super) struct Journal {
    /// Sequence of the last item, which an outline may have dropped.
    pub last: Option<u64>,
    pub delegated: bool,
    pub offsets: Vec<Option<i32>>,
    pub origins: Vec<(u64, String)>,
    pub items: Vec<Item>,
}

impl From<crate::Validated> for Journal {
    fn from(journal: crate::Validated) -> Self {
        let first = journal.items.first().map(|i| &i.event);
        Self {
            last: journal.items.last().map(|i| i.seq),
            delegated: matches!(first, Some(Entry::Opened(o)) if o.parent.is_some()),
            offsets: journal.offsets,
            origins: journal.origins,
            items: journal.items,
        }
    }
}

impl Journal {
    /// The entries whose text was deleted, as [`super::entry_of`] names them.
    pub fn cleared(&self, key: &SessionKey) -> Vec<String> {
        let gone = self.items.iter().filter(|item| crate::cleared(item));
        gone.map(|item| {
            let source = super::source_of(key, &self.origins, item.seq, 0, item.revision);
            super::entry_of(&source).to_owned()
        })
        .collect()
    }

    /// Drop the words and everything `Past` skips. Line numbers, revisions and citations stay.
    fn outline(mut self) -> Self {
        self.items.retain_mut(|item| {
            match &mut item.event {
                Entry::Placed(_) | Entry::Pending { .. } | Entry::Withdrawn { .. } => {}
                Entry::Words(m) => {
                    m.text = String::new();
                    m.files = vec![];
                }
                Entry::Note(_, note) => note.text = String::new(),
                Entry::ToolResult { text, files, .. } | Entry::LateTool { text, files, .. } => {
                    *text = String::new();
                    *files = vec![];
                }
                Entry::ChildSettled(child) => child.result = String::new(),
                Entry::Ended { why, answer } => {
                    *why = String::new();
                    *answer = None;
                }
                Entry::Shortened(s) => {
                    *s = Shortened {
                        cut: s.cut,
                        views: vec![],
                        summary: String::new(),
                        from: vec![],
                        notes: vec![],
                        anchors: Anchors::default(),
                        reason: String::new(),
                        marked: false,
                    };
                }
                Entry::Answer { answer, .. } => {
                    visible(answer);
                    // A line is numbered by the position of its block.
                    for block in &mut answer.blocks {
                        match block {
                            Block::Text(text) | Block::Result { text, .. } => *text = String::new(),
                            Block::Call { args, .. } => args.0 = String::new(),
                            Block::Media { data, .. } => *data = None,
                            Block::Opaque { raw, .. } => raw.0 = String::new(),
                        }
                    }
                }
                _ => return false,
            }
            true
        });
        self.items.shrink_to_fit();
        self
    }
}

type Kept = HashMap<String, (Edition, Arc<Journal>)>;

/// Shared by clones of one `Sessions`.
#[derive(Clone, Default)]
pub(crate) struct Outlines(Arc<Mutex<HashMap<Owner, Kept>>>);

impl Outlines {
    fn of(&self, owner: &Owner) -> Kept {
        let owners = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        owners.get(owner).cloned().unwrap_or_default()
    }

    fn keep(&self, owner: &Owner, kept: Kept) {
        let mut owners = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if kept.is_empty() {
            owners.remove(owner);
        } else {
            owners.insert(owner.clone(), kept);
        }
    }

    #[cfg(test)]
    pub(super) fn get(&self, key: &SessionKey) -> Option<Arc<Journal>> {
        Some(self.of(&key.owner).remove(&key.name)?.1)
    }
}

impl Sessions {
    /// The owner's readable journals, in full where `full` asks for it and as outlines
    /// elsewhere. A damaged journal is left out.
    pub(super) fn outlined(
        &self,
        owner: &Owner,
        full: impl Fn(&SessionKey) -> bool,
    ) -> Result<Vec<(SessionKey, Arc<Journal>)>, StoreError> {
        let mut known = self.outlines.of(owner);
        let mut kept = Kept::new();
        let mut journals = Vec::new();
        // The editions come before reading. A write in between then shows as a
        // change next time.
        for (name, stamp) in self.editions(owner)? {
            let key = SessionKey {
                owner: owner.clone(),
                name,
            };
            let old = known
                .remove(&key.name)
                .filter(|(old, _)| Some(old) == stamp.as_ref())
                .map(|(_, outline)| outline);
            let (journal, outline) = match old {
                Some(outline) if !full(&key) => (outline.clone(), outline),
                old => {
                    let Ok(journal) = self.journal(&key).map(Journal::from) else {
                        continue;
                    };
                    if full(&key) {
                        let outline = old.unwrap_or_else(|| Arc::new(journal.clone().outline()));
                        (Arc::new(journal), outline)
                    } else {
                        let outline = Arc::new(journal.outline());
                        (outline.clone(), outline)
                    }
                }
            };
            if let Some(stamp) = stamp {
                kept.insert(key.name.clone(), (stamp, outline));
            }
            journals.push((key, journal));
        }
        self.outlines.keep(owner, kept);
        Ok(journals)
    }

    /// The state of each journal of this owner, without reading it. `None` means
    /// that a further write could go unnoticed, so read that one again.
    ///
    /// # Errors
    /// If the journals cannot be listed.
    pub fn editions(&self, owner: &Owner) -> Result<Vec<(String, Option<Edition>)>, StoreError> {
        self.journals().list(owner)
    }

    /// The revision of these entries in the owner's readable journals, by session
    /// and sequence. Unchanged journals are not read again.
    pub(crate) fn revisions(
        &self,
        owner: &Owner,
        wanted: &HashMap<String, HashSet<u64>>,
    ) -> Result<HashMap<(String, u64), u64>, StoreError> {
        let mut revisions = HashMap::new();
        for (key, journal) in self.outlined(owner, |_| false)? {
            let Some(wanted) = wanted.get(&key.name) else {
                continue;
            };
            for item in journal.items.iter().filter(|i| wanted.contains(&i.seq)) {
                revisions.insert((key.name.clone(), item.seq), item.revision);
            }
        }
        Ok(revisions)
    }
}
