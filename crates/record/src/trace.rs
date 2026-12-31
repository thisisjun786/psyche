// SPDX-License-Identifier: AGPL-3.0-only
//! One session's summary tree, projected from a withdrawal-checked snapshot.
use crate::{Entries, past::visible};
use psys_types::{Block, Entry, Item, Seen, Stop};
use std::collections::{BTreeMap, HashMap};
use std::ops::Range;

/// Scoped to the journal. Both IDs use the durable Shortened sequence, never
/// the cut (a rebuild may replace the summary without moving its cut).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SummaryId {
    Recorded(u64),
    /// The messages newly covered by this handoff, after its predecessor.
    Added(u64),
}

#[derive(Debug, PartialEq, Eq)]
pub struct SummaryNode {
    pub id: SummaryId,
    pub cut: u64,
    /// Recorded handoff or a short extract identifying an added range.
    pub text: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum SummaryPage<'a> {
    Messages(Vec<&'a Item>),
    Summaries(Vec<&'a SummaryNode>),
}

struct Step {
    node: SummaryNode,
    previous: Option<u64>,
    added: Option<SummaryNode>,
    range: Range<usize>,
}

pub struct SummaryTrace {
    steps: BTreeMap<u64, Step>,
    // Order by placement, but return the immutable arrival and its original ID.
    messages: Vec<(u64, Item)>,
}

impl Entries {
    /// Consume the trusted view once. Page requests neither reread the journal
    /// nor copy full messages. Refresh the snapshot after a withdrawal.
    pub fn summary_trace(mut self) -> SummaryTrace {
        self.filter_calls();
        let mut trace = SummaryTrace {
            steps: BTreeMap::new(),
            messages: vec![],
        };
        let mut arrivals = HashMap::new();
        for mut item in self.items {
            let seq = item.seq;
            if self.withdrawn.contains(&seq)
                && !matches!(item.event, Entry::Shortened(_) | Entry::Answer { .. })
            {
                continue;
            }
            match &mut item.event {
                Entry::Words(m) => {
                    arrivals.insert(m.id, item);
                }
                Entry::Placed(id) => {
                    if let Some(original) = arrivals.remove(id) {
                        trace.messages.push((seq, original));
                    }
                }
                Entry::Answer { answer, .. }
                    if matches!(answer.end, Some(Stop::Calls | Stop::Done)) =>
                {
                    visible(answer);
                    if answer
                        .blocks
                        .iter()
                        .any(|b| !matches!(b, Block::Text(t) if t.is_empty()))
                    {
                        trace.messages.push((seq, item));
                    }
                }
                Entry::Note(_, note) if note.seen == Seen::Everyone => {
                    trace.messages.push((seq, item))
                }
                Entry::ToolResult { .. } | Entry::LateTool { .. } | Entry::ChildSettled(_) => {
                    trace.messages.push((seq, item));
                }
                Entry::Shortened(s) => {
                    trace.push(seq, s.cut, std::mem::take(&mut s.summary));
                }
                _ => {}
            }
        }
        trace
    }

    // Past attributes the tool and its arguments to the result's source.
    // Match backwards so a reused ID cannot authorize an earlier call.
    fn filter_calls(&mut self) {
        let mut results = HashMap::new();
        for item in self.items.iter_mut().rev() {
            let id = match &mut item.event {
                Entry::ToolResult { id, .. } | Entry::LateTool { id, .. } => id,
                Entry::ChildSettled(c) => &c.call_id,
                Entry::Answer { answer, .. } => {
                    for block in &mut answer.blocks {
                        if let Block::Call { id, .. } = block
                            && (answer.end != Some(Stop::Calls)
                                || results.remove(id.as_str()) != Some(true))
                        {
                            // Preserve part numbers for surviving text sources.
                            *block = Block::Text(String::new());
                        }
                    }
                    continue;
                }
                _ => continue,
            };
            results.insert(id.as_str(), !self.withdrawn.contains(&item.seq));
        }
    }
}

impl SummaryTrace {
    fn push(&mut self, seq: u64, cut: u64, text: String) {
        let end = self.messages.partition_point(|(at, _)| *at <= cut);
        // Replacing a handoff at the same cut (e.g. after a withdrawal)
        // starts again from surviving originals, never from stale text.
        let previous = self
            .steps
            .last_key_value()
            .filter(|(_, step)| step.node.cut < cut);
        let start = previous.map_or(0, |(_, step)| step.range.end);
        let added = (previous.is_some() && start < end).then(|| SummaryNode {
            id: SummaryId::Added(seq),
            cut,
            text: excerpt(&self.messages[start].1),
        });
        self.steps.insert(
            seq,
            Step {
                node: SummaryNode {
                    id: SummaryId::Recorded(seq),
                    cut,
                    text,
                },
                previous: previous.map(|(&id, _)| id),
                added,
                range: start..end,
            },
        );
    }

    /// Every surviving original in the order the conversation read it, with
    /// that position. Private notes and hidden reasoning are not among them.
    pub fn originals(&self) -> impl Iterator<Item = (u64, &Item)> {
        self.messages.iter().map(|(at, item)| (*at, item))
    }

    pub fn latest(&self) -> Option<&SummaryNode> {
        self.steps.last_key_value().map(|(_, step)| &step.node)
    }

    /// One level, in journal order. Unknown IDs return None. An exhausted
    /// offset or a zero limit returns an empty page of the original kind.
    pub fn expand(&self, id: SummaryId, offset: usize, limit: usize) -> Option<SummaryPage<'_>> {
        let (SummaryId::Recorded(seq) | SummaryId::Added(seq)) = id;
        let step = self.steps.get(&seq)?;
        if matches!(id, SummaryId::Added(_)) {
            step.added.as_ref()?;
        } else if let Some(previous) = step.previous {
            let children =
                std::iter::once(&self.steps.get(&previous)?.node).chain(step.added.as_ref());
            return Some(SummaryPage::Summaries(
                children.skip(offset).take(limit).collect(),
            ));
        }
        Some(SummaryPage::Messages(
            self.messages[step.range.clone()]
                .iter()
                .skip(offset)
                .take(limit)
                .map(|(_, item)| item)
                .collect(),
        ))
    }
}

fn excerpt(item: &Item) -> String {
    let text = match &item.event {
        Entry::Words(m) => &m.text,
        Entry::Note(_, n) => &n.text,
        Entry::Answer { answer, .. } => answer
            .blocks
            .iter()
            .find_map(|b| match b {
                Block::Text(text) if !text.trim().is_empty() => Some(text),
                Block::Call { tool, .. } => Some(tool),
                _ => None,
            })
            .map_or("", String::as_str),
        Entry::ToolResult { text, .. } | Entry::LateTool { text, .. } => text,
        Entry::ChildSettled(c) => &c.result,
        _ => "",
    };
    text.chars().take(160).collect()
}
