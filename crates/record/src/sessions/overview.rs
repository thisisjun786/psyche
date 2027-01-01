// SPDX-License-Identifier: AGPL-3.0-only
//! The owner's sessions at a glance, from one read of each journal.
use super::*;
use crate::past::{line_source, withdrawals};
use std::collections::{HashMap, HashSet};

/// What a list of conversations shows about one of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Overview {
    pub info: SessionInfo,
    /// Where it was opened.
    pub folder: Option<String>,
    /// The start of the first line the person wrote and has not withdrawn.
    pub about: Option<String>,
}

/// The facts of one readable journal that other journals can change.
struct Facts {
    folder: Option<String>,
    origins: Vec<(u64, String)>,
    /// Sequence, revision and first line of every message with words in it.
    words: Vec<(u64, u64, String)>,
}

/// The first line with words in it, shortened for a list.
fn first_line(text: &str) -> Option<String> {
    const MAX: usize = 100;
    let line = text.lines().map(str::trim).find(|line| !line.is_empty())?;
    Some(line.chars().take(MAX).collect())
}

impl Sessions {
    /// Every session of the owner, by name. This opens no journal.
    pub fn keys(&self, owner: &Owner) -> Result<Vec<SessionKey>, StoreError> {
        let dir = match fs::read_dir(self.root.join(owner_id(owner))) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
            other => other.map_err(unsure)?,
        };
        let mut keys = Vec::new();
        for file in dir {
            let path = file.map_err(unsure)?.path();
            if let Some(name) = decode(&path) {
                keys.push(SessionKey {
                    owner: owner.clone(),
                    name,
                });
            }
        }
        keys.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(keys)
    }

    fn info(&self, key: SessionKey, items: Option<&[Item]>) -> SessionInfo {
        let title = match fs::read_to_string(self.path(&key).with_extension("title")) {
            Ok(value) => Ok(Some(value)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        };
        let damaged = items.is_none() || title.is_err();
        let items = items.unwrap_or_default();
        let last = items.last();
        let ended = last.and_then(|last| {
            let run = items.iter().rev().filter(|i| i.run == last.run);
            run.filter_map(|i| match &i.event {
                Entry::Ended { why, .. } => Some(why.clone()),
                _ => None,
            })
            .next()
        });
        SessionInfo {
            key,
            title: title.unwrap_or_default(),
            started: items.first().map(|i| i.at),
            last: last.map(|i| i.at),
            ended,
            damaged,
        }
    }

    pub fn list(&self, owner: &Owner) -> Result<Vec<SessionInfo>, StoreError> {
        let keys = self.keys(owner)?.into_iter();
        Ok(keys
            .map(|key| {
                let items = self.items(&key).ok();
                self.info(key, items.as_deref())
            })
            .collect())
    }

    /// The conversations a person can return to, including damaged ones.
    /// Delegated tasks are left out. A withdrawal in any session hides the
    /// line it names here, like in [`Self::entries`], but no journal is read
    /// twice.
    pub fn overview(&self, owner: &Owner) -> Result<Vec<Overview>, StoreError> {
        let mut fallen = HashSet::new();
        let mut through = HashMap::new();
        let mut delegated = HashSet::new();
        let mut read = Vec::new();
        for key in self.keys(owner)? {
            let Ok(journal) = self.journal(&key) else {
                read.push((self.info(key, None), None));
                continue;
            };
            let items = &journal.items;
            fallen.extend(withdrawals(items));
            if let Some(last) = items.last() {
                through.insert(key.name.clone(), last.seq);
            }
            let mut facts = Facts {
                folder: None,
                origins: journal.origins,
                words: Vec::new(),
            };
            for item in items {
                match &item.event {
                    // A journal has one opening, and it comes first.
                    Entry::Opened(opening) => {
                        facts.folder = Some(opening.grant.folder.clone());
                        if opening.parent.is_some() {
                            delegated.insert(key.name.clone());
                        }
                    }
                    // A start can survive even when the child is unreadable.
                    Entry::ChildStarted(start) if start.child.owner == *owner => {
                        delegated.insert(start.child.name.clone());
                    }
                    Entry::Words(message) => {
                        let line = first_line(&message.text);
                        facts
                            .words
                            .extend(line.map(|line| (item.seq, item.revision, line)));
                    }
                    _ => {}
                }
            }
            read.push((self.info(key, Some(items)), Some(facts)));
        }
        let standing = |key: &SessionKey, origins: &[(u64, String)], seq: u64, revision| {
            let mut origin = key.clone();
            if let Some((_, name)) = origins.get(origins.partition_point(|(end, _)| *end < seq)) {
                // A copy whose original is gone cannot be checked.
                if name == &key.name || through.get(name).is_none_or(|last| *last < seq) {
                    return false;
                }
                origin.name.clone_from(name);
            }
            let id = crate::identity(&origin).to_string();
            !fallen.contains(&line_source(&id, seq, 0, revision))
        };
        read.retain(|(info, _)| !delegated.contains(&info.key.name));
        Ok(read
            .into_iter()
            .map(|(info, facts)| {
                let (folder, about) = facts.map_or((None, None), |facts| {
                    let mut words = facts.words.into_iter();
                    let about = words.find(|(seq, revision, _)| {
                        standing(&info.key, &facts.origins, *seq, *revision)
                    });
                    (facts.folder, about.map(|(.., line)| line))
                });
                Overview {
                    info,
                    folder,
                    about,
                }
            })
            .collect())
    }
}

#[cfg(test)]
mod tests;
