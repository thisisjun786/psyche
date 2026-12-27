// SPDX-License-Identifier: MIT
//! Select intact offers for one replayed request. No session state or delivery writes.
use psyche_outlets::{
    model::{Block, Request},
    outlets::{HeardIn, NeedsCompaction, Note, SelectNotes, SourceRef},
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
}

type Classify<'a> = dyn Fn(&HeardIn, &str, &Note) -> Option<Evidence> + Sync + 'a;

/// Policy for one turn. The host meters the complete provider input, including
/// framing, in the same units as the model window and the reply allowance.
/// Adding a block must never decrease the charge.
pub struct Assembler<'a> {
    pub window: u64,
    pub input_tokens: &'a (dyn Fn(&Request) -> u64 + Sync),
    pub allows: &'a (dyn Fn(&HeardIn, &SourceRef) -> bool + Sync),
    /// Return None for inapplicable, expired or untrusted offers.
    pub classify: &'a Classify<'a>,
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
        for (i, (plug, note)) in candidates.iter().enumerate() {
            if note.text.is_empty() || !note.from.iter().all(|s| self.allows(input, s)) {
                continue;
            }
            let Some(evidence) = (self.classify)(input, plug, note) else {
                continue;
            };
            if evidence
                .ranges
                .iter()
                .any(|&(index, start, end)| index >= note.from.len() || start >= end)
            {
                continue;
            }
            ranked.push((i, evidence));
        }
        ranked.sort_by_key(|(i, evidence)| {
            let (plug, note) = &candidates[*i];
            (evidence.priority.order(), plug, &note.from, &note.text)
        });

        // A collector may suppress an already delivered correction and still
        // offer its predecessor. Keep the version floor from the replay.
        let mut corrected = BTreeMap::<String, u64>::new();
        if ranked
            .first()
            .is_some_and(|(_, e)| matches!(e.priority, Priority::Correction { .. }))
        {
            for (plug, note) in retained {
                if note.from.iter().all(|s| self.allows(input, s))
                    && let Some(Evidence {
                        priority: Priority::Correction { subject, version },
                        ..
                    }) = (self.classify)(input, plug, note)
                {
                    corrected
                        .entry(subject)
                        .and_modify(|v| *v = (*v).max(version))
                        .or_insert(version);
                }
            }
        }
        let mut provenance = BTreeSet::new();
        let mut texts = BTreeSet::new();
        let mut chosen = vec![];
        let mut required = 0;
        for (i, Evidence { priority, ranges }) in ranked {
            let note = &candidates[i].1;
            let optional = matches!(priority, Priority::Optional { .. });
            if let Priority::Correction { subject, version } = priority {
                if corrected
                    .get(&subject)
                    .is_some_and(|&current| current >= version)
                {
                    continue;
                }
                corrected.insert(subject, version);
            }
            let mut sources: Vec<_> = if ranges.is_empty() {
                note.from.iter().map(|s| (s, None)).collect()
            } else {
                ranges
                    .into_iter()
                    .map(|(index, start, end)| (&note.from[index], Some((start, end))))
                    .collect()
            };
            sources.sort_unstable();
            sources.dedup();
            // Distinct duties can share a source. Do not let an ordinary
            // paraphrase displace a duty or repeat its provenance.
            if !texts.insert((&note.text, sources.clone())) {
                continue;
            }
            let repeated = !sources.is_empty() && !provenance.insert(sources);
            if optional {
                if repeated {
                    continue;
                }
            } else {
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
