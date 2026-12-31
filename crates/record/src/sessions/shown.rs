// SPDX-License-Identifier: AGPL-3.0-only
//! What the next request of a session still shows verbatim.
use super::*;
use crate::past::{line_source, visible};
use std::collections::HashMap;

/// Original lines and private notes that a recall must not send again.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Shown {
    /// Plug name and note, including notes a handoff carried over.
    pub notes: Vec<(String, Note)>,
    /// The same line identities as `Past`, with the UTF-8 bytes on display.
    pub lines: Vec<(SourceRef, std::ops::Range<usize>)>,
}

impl Sessions {
    /// Lines behind the last handoff survive only as a summary, so they are
    /// left out and can be recalled. That includes the few tool results a
    /// handoff keeps for unfinished work: repeating one is harmless, while
    /// calling a lost line visible would hide it for good.
    pub fn shown(&self, key: &SessionKey) -> Result<Shown, StoreError> {
        let journal = self.journal(key)?;
        let mut shown = Shown::default();
        let mut cut = 0;
        let mut views = HashMap::new();
        for item in &journal.items {
            if let Entry::Shortened(s) = &item.event {
                cut = s.cut;
                views = s.views.iter().cloned().collect();
                shown.notes = s.notes.iter().map(|n| (String::new(), n.clone())).collect();
            }
        }
        // Words count from the place they were sent, not from their arrival.
        // The current run may still send what is waiting. An ended one won't.
        let ended = journal
            .items
            .iter()
            .rev()
            .find(|i| matches!(i.event, Entry::Ended { .. }))
            .map_or(0, |i| i.seq);
        let placed = crate::past::placements(&journal.items);
        let session = crate::identity(key).to_string();
        let mut origins = journal
            .origins
            .into_iter()
            .map(|(end, name)| {
                let owner = key.owner.clone();
                (
                    end,
                    crate::identity(&SessionKey { owner, name }).to_string(),
                )
            })
            .peekable();
        for item in journal.items {
            while origins.peek().is_some_and(|(end, _)| *end < item.seq) {
                origins.next();
            }
            let origin = origins.peek().map_or(&session, |(_, id)| id);
            let mut line = |part, range| {
                let source = line_source(origin, item.seq, part, item.revision);
                shown.lines.push((source, range));
            };
            match item.event {
                Entry::Words(m) if placed.get(&m.id).map_or(item.seq > ended, |seq| *seq > cut) => {
                    line(0, 0..m.text.len());
                }
                _ if item.seq <= cut => {}
                Entry::Note(name, note) => shown.notes.push((name, note)),
                Entry::ToolResult { view, gaps, .. } | Entry::LateTool { view, gaps, .. } => {
                    let view = views.remove(&item.seq).unwrap_or(view);
                    // One entry for each part, so that no gap counts as shown.
                    if gaps.is_empty() {
                        line(0, view);
                    } else {
                        for part in output::parts(&view, &gaps) {
                            line(0, part);
                        }
                    }
                }
                Entry::ChildSettled(child) => line(0, 0..child.result.len()),
                // An answer that broke off is not part of later requests.
                Entry::Answer { mut answer, .. }
                    if matches!(answer.end, Some(Stop::Done | Stop::Calls)) =>
                {
                    visible(&mut answer);
                    for (part, block) in answer.blocks.iter().enumerate() {
                        if let Block::Text(text) = block {
                            line(part, 0..text.len());
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(shown)
    }
}
