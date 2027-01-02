// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::past::{Journal, Want, line_source, visible, withdrawals};
use std::collections::{BTreeSet, HashMap, HashSet};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    pub seq: u64,
    pub at: Option<At>,
    pub receipt: crate::tools::Launched,
}

/// Withdrawal-checked inputs for a new handoff, tied to one journal snapshot.
pub struct RebuildView {
    pub entries: Entries,
    pub(crate) key: SessionKey,
    pub(crate) through: usize,
    pub(crate) omissions: [u8; 32],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entries {
    pub items: Vec<Item>,
    /// Recorded offsets by raw sequence minus one, including any gaps.
    pub utc_offsets: Vec<Option<i32>>,
    /// Inclusive end and original session of each copied range.
    pub origins: Vec<(u64, SessionKey)>,
    /// Withdrawn or unconfirmable, including copied lines whose original
    /// journal is missing, damaged or shorter than the copied sequence.
    pub withdrawn: BTreeSet<u64>,
    pub launches: Vec<Launch>,
}

// An unavailable answer can have several parts. A withdrawal of its
// first part cannot acknowledge the loss of the entire original.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Omission {
    Missing(u64),
    Withdrawn(SourceRef),
}

// Sorted, length-delimited identities avoid storing conversation data or
// an unbounded list of source references with every rebuilt handoff.
fn omissions(sources: &BTreeSet<Omission>) -> [u8; 32] {
    let mut digest = Sha256::new();
    for source in sources {
        match source {
            Omission::Missing(seq) => {
                digest.update([0]);
                digest.update(seq.to_le_bytes());
            }
            Omission::Withdrawn(source) => {
                digest.update([1]);
                digest.update((source.id.len() as u64).to_le_bytes());
                digest.update(&source.id);
                digest.update(source.revision.to_le_bytes());
            }
        }
    }
    digest.finalize().into()
}

type Related = (HashSet<SourceRef>, HashMap<String, u64>);

fn related_in(items: &[Item], others: &[(SessionKey, Arc<Journal>)]) -> Related {
    let mut fallen = withdrawals(items);
    let mut through = HashMap::new();
    for (other, journal) in others {
        fallen.extend(journal.fallen.iter().cloned());
        through.extend(journal.last.map(|last| (other.name.clone(), last)));
    }
    (fallen, through)
}

impl Sessions {
    /// What any journal of the owner withdrew, and where each of the others ends.
    /// Unchanged ones are not read again.
    pub(super) fn related(&self, key: &SessionKey, items: &[Item]) -> Result<Related, StoreError> {
        let others = self.outlined(&key.owner, |other| match other == key {
            true => Want::Nothing,
            false => Want::Outline,
        })?;
        Ok(related_in(items, &others))
    }

    /// Trusted application view. Sequence numbers include gaps for raw records.
    pub fn entries(&self, key: &SessionKey) -> Result<Entries, StoreError> {
        Ok(self.rebuild_view(key)?.entries)
    }

    /// Like `entries`, retaining the basis for [`crate::Session::record_rebuilt`].
    pub fn rebuild_view(&self, key: &SessionKey) -> Result<RebuildView, StoreError> {
        self.view(key, false)
    }

    /// Like `entries`, but read only this journal and the ones it was forked
    /// from, however many sessions the owner has. A withdrawal in any other
    /// session reaches this file by the sweep that completes it, and the writer
    /// of an open session checks its sources again before every request.
    pub fn current(&self, key: &SessionKey) -> Result<Entries, StoreError> {
        Ok(self.view(key, true)?.entries)
    }

    fn view(&self, key: &SessionKey, own: bool) -> Result<RebuildView, StoreError> {
        let journal = self.journal(key)?;
        let mut items = journal.items;
        let (fallen, through) = if own {
            let names: BTreeSet<_> = journal.origins.iter().map(|(_, name)| name).collect();
            let read = |name: &String| {
                let origin = SessionKey {
                    owner: key.owner.clone(),
                    name: name.clone(),
                };
                let journal = self.journal(&origin).ok()?;
                Some((origin, Arc::new(journal.into())))
            };
            let others = names.into_iter().filter(|name| **name != key.name);
            related_in(&items, &others.filter_map(read).collect::<Vec<_>>())
        } else {
            self.related(key, &items)?
        };
        let origins: Vec<_> = journal
            .origins
            .into_iter()
            .map(|(end, name)| {
                (
                    end,
                    SessionKey {
                        owner: key.owner.clone(),
                        name,
                    },
                )
            })
            .collect();
        let mut withdrawn = BTreeSet::new();
        let mut ranges = origins.iter().peekable();
        let mut hidden_answers = HashSet::new();
        // Older handoffs only list note dependencies. Their prompts can also
        // contain any earlier line, including the retained tail. Until the
        // writer observes its withdrawal, the handoff cannot be trusted.
        let mut losses = BTreeSet::new();
        let mut reconciled = false;
        let mut previous_cut = None;
        for item in &mut items {
            while ranges.peek().is_some_and(|(end, _)| *end < item.seq) {
                ranges.next();
            }
            let origin = ranges.peek().map(|(_, k)| k);
            let missing =
                origin.is_some_and(|k| through.get(&k.name).copied().unwrap_or(0) < item.seq);
            let id = crate::identity(origin.unwrap_or(key)).to_string();
            let mut lost = |part| {
                if missing {
                    losses.insert(Omission::Missing(item.seq));
                    reconciled = false;
                    return true;
                }
                let source = line_source(&id, item.seq, part, item.revision);
                if fallen.contains(&source) {
                    losses.insert(Omission::Withdrawn(source));
                    reconciled = false;
                    return true;
                }
                false
            };
            let depends = |from: &[SourceRef]| from.iter().any(|s| fallen.contains(s));
            match &mut item.event {
                Entry::Words(m) if lost(0) => {
                    m.text.clear();
                    m.files.clear();
                }
                Entry::Note(_, n) if lost(0) || depends(&n.from) => n.text.clear(),
                Entry::ToolResult {
                    text,
                    view,
                    from,
                    gaps,
                    repeats,
                    files,
                    ..
                }
                | Entry::LateTool {
                    text,
                    view,
                    from,
                    gaps,
                    repeats,
                    files,
                    ..
                } if lost(0) || depends(from) => {
                    text.clear();
                    *view = 0..0;
                    gaps.clear();
                    repeats.clear();
                    files.clear();
                }
                Entry::ChildSettled(c) if lost(0) => c.result.clear(),
                Entry::Answer { answer, .. } if missing => {
                    // A copied answer can consist solely of calls or images.
                    // No part can be checked against the missing original.
                    losses.insert(Omission::Missing(item.seq));
                    reconciled = false;
                    answer.blocks.clear();
                    hidden_answers.insert(item.run);
                }
                Entry::Answer { answer, .. } => {
                    // Past numbers the visible parts, including opaque Responses messages.
                    let mut shown = answer.clone();
                    visible(&mut shown);
                    let mut changed = false;
                    for (part, block) in shown.blocks.iter_mut().enumerate() {
                        if let Block::Text(text) = block
                            && lost(part)
                        {
                            text.clear();
                            changed = true;
                        }
                    }
                    if !changed {
                        continue;
                    }
                    *answer = shown;
                    hidden_answers.insert(item.run);
                }
                Entry::Ended {
                    answer: Some(text), ..
                } if missing || hidden_answers.contains(&item.run) => text.clear(),
                Entry::RebuildProgress { summary, from, .. } if missing || depends(from) => {
                    summary.clear()
                }
                Entry::Withdrawn { source } => {
                    losses.remove(&Omission::Withdrawn(source.clone()));
                    continue;
                }
                Entry::Shortened(s) => {
                    // Only incremental handoffs inherit a checked prefix.
                    // Every rebuild must independently match all losses,
                    // even if a prior rebuild already accounted for them.
                    let prior = previous_cut.replace(s.cut);
                    if missing {
                        losses.insert(Omission::Missing(item.seq));
                        reconciled = false;
                    } else if let Some(stamp) = journal.summary_omissions.get(&item.seq) {
                        reconciled = *stamp == omissions(&losses);
                    } else if prior == Some(s.cut) {
                        reconciled = false;
                    }
                    if !missing
                        && (losses.is_empty() || reconciled)
                        && !depends(&s.from)
                        && !s.notes.iter().any(|n| depends(&n.from))
                    {
                        continue;
                    }
                    s.summary.clear();
                    for n in &mut s.notes {
                        if missing || depends(&n.from) {
                            n.text.clear();
                        }
                    }
                }
                _ => continue,
            }
            withdrawn.insert(item.seq);
        }
        if !withdrawn.is_empty() {
            redact_pending_handoffs(&mut items, &mut withdrawn);
        }
        // A plain deletion reaches no handoff.
        withdrawn.append(&mut super::clear::hide(&mut items));
        Ok(RebuildView {
            key: key.clone(),
            through: journal.offsets.len(),
            omissions: omissions(&losses),
            entries: Entries {
                items,
                utc_offsets: journal.offsets,
                origins,
                withdrawn,
                launches: journal.launches,
            },
        })
    }
}

// A pending call can already be in a handoff before its result supplies
// the source ID. Invalidate intervening handoffs on loss of that result.
// Each affected handoff is removed from this stack only once.
fn redact_pending_handoffs(items: &mut [Item], withdrawn: &mut BTreeSet<u64>) {
    let mut calls = HashMap::new();
    let mut handoffs = Vec::new();
    for item in items {
        let id = match &mut item.event {
            Entry::Answer { answer, .. } if answer.end == Some(Stop::Calls) => {
                for block in &answer.blocks {
                    if let Block::Call { id, .. } = block {
                        calls.insert(id.as_str(), item.seq);
                    }
                }
                continue;
            }
            Entry::Shortened(s) => {
                handoffs.push((item.seq, &mut s.summary));
                continue;
            }
            Entry::ToolResult { id, .. } | Entry::LateTool { id, .. } => id,
            Entry::ChildSettled(c) => &c.call_id,
            _ => continue,
        };
        if let Some(start) = calls.remove(id.as_str())
            && withdrawn.contains(&item.seq)
        {
            let first = handoffs.partition_point(|(seq, _)| *seq < start);
            for (seq, text) in handoffs.drain(first..) {
                text.clear();
                withdrawn.insert(seq);
            }
        }
    }
}

#[cfg(test)]
mod tests;
