// SPDX-License-Identifier: AGPL-3.0-only
//! Select intact offers for one replayed request. No session state or delivery writes.
use psyche_outlets::{
    model::{Block, Request},
    outlets::{HeardIn, NeedsCompaction, Note, Seen, SelectNotes, SourceRef},
};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
};

/// Supplied by the host from current, trusted records, never parsed from a prompt.
pub enum Priority {
    /// Keep the newest version of each subject.
    Correction { subject: String, version: u64 },
    /// Only obligations already accepted and still open qualify.
    Obligation,
    /// Larger scores come first, relevance before source preference.
    Optional {
        relevance: u32,
        source_priority: u32,
    },
}

impl Priority {
    fn order(&self) -> (u8, Reverse<u64>, Reverse<u32>) {
        match self {
            Self::Correction { version, .. } => (0, Reverse(*version), Reverse(0)),
            Self::Obligation => (1, Reverse(0), Reverse(0)),
            Self::Optional {
                relevance,
                source_priority,
            } => (2, Reverse(u64::from(*relevance)), Reverse(*source_priority)),
        }
    }
}

/// Metadata for one indivisible note. Ranges are (index in Note.from,
/// start byte, exclusive end byte). Empty means whole-source provenance.
pub struct Evidence {
    pub priority: Priority,
    pub ranges: Vec<(usize, u32, u32)>,
    /// The collector already leaves out what the request shows. Another text
    /// from the same source is then new evidence, not a paraphrase.
    pub collected: bool,
}

type Classify<'a> = dyn Fn(&HeardIn, &str, &Note) -> Option<Evidence> + Sync + 'a;

/// Policy for one turn. The host meters the complete provider input, including
/// framing, in the same units as the model window and the reply allowance.
/// Adding a block must never decrease the charge.
pub struct Assembler<'a> {
    pub window: u64,
    pub input_tokens: &'a (dyn Fn(&Request) -> u64 + Sync),
    pub allows: &'a (dyn Fn(&HeardIn, &SourceRef) -> bool + Sync),
    /// Classify both replayed notes and new offers from trusted metadata.
    /// Return None for inapplicable, expired or untrusted evidence.
    pub classify: &'a Classify<'a>,
}

type Provenance<'a> = Vec<(&'a SourceRef, Option<(u32, u32)>)>;

/// A note that passed the policy, with its canonical provenance.
struct Ranked<'a> {
    priority: Priority,
    sources: Provenance<'a>,
    collected: bool,
}

#[derive(Default)]
struct Correction {
    model_only: Option<u64>,
    everyone: Option<u64>,
}

impl Correction {
    // A newer revision supersedes both audiences. The current revision
    // can still be offered once to each audience.
    fn record(&mut self, version: u64, seen: Seen) -> bool {
        if self.model_only.max(self.everyone) > Some(version) {
            return false;
        }
        let current = match seen {
            Seen::ModelOnly => &mut self.model_only,
            Seen::Everyone => &mut self.everyone,
        };
        current.replace(version) != Some(version)
    }
}

fn snapshot<'a>(plug: &'a str, note: &'a Note) -> (&'a str, &'a str, bool) {
    (plug, &note.text, note.seen == Seen::Everyone)
}

impl Assembler<'_> {
    fn evidence<'n>(&self, input: &HeardIn, plug: &str, note: &'n Note) -> Option<Ranked<'n>> {
        if note.text.is_empty() || !note.from.iter().all(|s| self.allows(input, s)) {
            return None;
        }
        let Evidence {
            priority,
            ranges,
            collected,
        } = (self.classify)(input, plug, note)?;
        let mut sources = Vec::new();
        if ranges.is_empty() {
            sources.extend(note.from.iter().map(|s| (s, None)));
        } else {
            for (index, start, end) in ranges {
                if start >= end {
                    return None;
                }
                sources.push((note.from.get(index)?, Some((start, end))));
            }
        }
        sources.sort_unstable();
        sources.dedup();
        Some(Ranked {
            priority,
            sources,
            collected,
        })
    }
}

impl SelectNotes for Assembler<'_> {
    fn allows(&self, input: &HeardIn, source: &SourceRef) -> bool {
        (self.allows)(input, source)
    }

    fn select(
        &self,
        input: &HeardIn,
        mut request: Request,
        retained: &[(String, Note)],
        candidates: &[(String, Note)],
    ) -> Result<Vec<usize>, NeedsCompaction> {
        let limit = self
            .window
            .checked_sub(request.max_output.into())
            .ok_or(NeedsCompaction)?;
        let mut ranked = Vec::new();
        let mut offered = BTreeSet::new();
        for (i, (plug, note)) in candidates.iter().enumerate() {
            if let Some(found) = self.evidence(input, plug, note) {
                if found.sources.is_empty() {
                    offered.insert(snapshot(plug, note));
                }
                ranked.push((i, found));
            }
        }
        ranked.sort_by_key(|(i, found)| {
            let (plug, note) = &candidates[*i];
            (found.priority.order(), plug, &note.from, &note.text)
        });

        // Replayed notes can outlive the collector that originally offered
        // them. Keep their correction versions and exact quote ranges.
        let mut corrected = BTreeMap::<String, Correction>::new();
        let mut texts = BTreeMap::<_, BTreeSet<_>>::new();
        let mut snapshots = BTreeSet::new();
        let mut changed = BTreeSet::new();
        if !ranked.is_empty() {
            for (plug, note) in retained.iter().rev() {
                // Even an expired observation separates two equal snapshots.
                if note.from.is_empty() && !offered.contains(&snapshot(plug, note)) {
                    changed.insert(plug);
                }
                let Some(Ranked {
                    priority, sources, ..
                }) = self.evidence(input, plug, note)
                else {
                    continue;
                };
                if sources.is_empty() {
                    // Duties persist across changes to the plug's optional snapshot.
                    if !matches!(priority, Priority::Optional { .. }) || !changed.contains(plug) {
                        snapshots.insert(snapshot(plug, note));
                    }
                } else {
                    texts
                        .entry((note.seen == Seen::Everyone, sources))
                        .or_default()
                        .insert(&note.text);
                }
                if let Priority::Correction { subject, version } = priority {
                    corrected
                        .entry(subject)
                        .or_default()
                        .record(version, note.seen);
                }
            }
        }
        let mut chosen = vec![];
        let mut required = 0;
        for (i, found) in ranked {
            let Ranked {
                priority,
                sources,
                collected,
            } = found;
            let (plug, note) = &candidates[i];
            let optional = matches!(priority, Priority::Optional { .. });
            if let Priority::Correction { subject, version } = priority
                && !corrected
                    .entry(subject)
                    .or_default()
                    .record(version, note.seen)
            {
                continue;
            }
            // Within one visibility, distinct duties can share a source
            // but optional paraphrases cannot repeat its provenance, unless
            // the collector has already compared them.
            if sources.is_empty() {
                if !snapshots.insert(snapshot(plug, note)) {
                    continue;
                }
            } else {
                let prior = texts
                    .entry((note.seen == Seen::Everyone, sources))
                    .or_default();
                if (optional && !collected && !prior.is_empty()) || !prior.insert(&note.text) {
                    continue;
                }
            }
            if !optional {
                required += 1;
            }
            chosen.push(i);
        }

        // Charge whole prefixes against the actual replay, including the new
        // words. Binary search bounds the number of full-history tokenizations.
        let message = request
            .messages
            .len()
            .checked_sub(1)
            .ok_or(NeedsCompaction)?;
        let base = request.messages[message].blocks.len();
        let mut fits = |count: usize| {
            let blocks = &mut request.messages[message].blocks;
            blocks.truncate(base + count);
            for &i in &chosen[blocks.len() - base..count] {
                blocks.push(Block::Text(candidates[i].1.text.clone()));
            }
            (self.input_tokens)(&request) <= limit
        };
        if !fits(required) {
            return Err(NeedsCompaction);
        }
        let mut high = chosen.len();
        let mut low = required;
        while low < high {
            let mid = low + (high - low).div_ceil(2);
            if fits(mid) { low = mid } else { high = mid - 1 }
        }
        chosen.truncate(low);
        Ok(chosen)
    }
}
