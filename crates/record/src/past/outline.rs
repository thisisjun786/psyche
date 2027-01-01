// SPDX-License-Identifier: AGPL-3.0-only
//! Which lines exist and which are lost depends on every journal of the owner, but never on
//! the words in them. Keep each journal without its words until its file changes.
use super::visible;
use crate::Sessions;
use psys_outlets::store::StoreError;
use psys_types::*;
use std::{
    collections::HashMap,
    fs::Metadata,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, SystemTime},
};

/// A second write within one tick of the file clock can leave the time and length as they
/// were. Files changed this recently are read again. FAT has the coarsest clock, two seconds.
const TICK: Duration = Duration::from_secs(2);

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

/// Tells one state of a file from another without reading it.
#[derive(Clone, PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: SystemTime,
    // Unlike the modification time, no caller can set the change time back.
    #[cfg(unix)]
    change: (u64, u64, i64, i64),
}

impl Stamp {
    /// `None` if a further write could go unnoticed.
    fn settled(file: &Metadata) -> Option<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        let modified = file.modified().ok()?;
        if modified.elapsed().ok()? < TICK {
            return None;
        }
        Some(Self {
            len: file.len(),
            modified,
            #[cfg(unix)]
            change: (file.dev(), file.ino(), file.ctime(), file.ctime_nsec()),
        })
    }
}

type Kept = HashMap<String, (Stamp, Arc<Journal>)>;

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
        for key in self.keys(owner)? {
            // Before reading. A write in between then shows as a change next time.
            let stamp = std::fs::metadata(self.path(&key))
                .ok()
                .and_then(|file| Stamp::settled(&file));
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
}
