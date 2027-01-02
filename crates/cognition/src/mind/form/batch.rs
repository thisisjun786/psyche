// SPDX-License-Identifier: AGPL-3.0-only
use super::source::{self, Lens, charge};
use crate::mind::ports::Said;
use psys_outlets::past::LineGroup;
use std::ops::Range;

// The limit holds for the whole request in any script, so the instructions and
// the schema have their part of it and `charge` rounds each character up.
pub(super) const TOKENS: usize = 16_384;
const BUDGET: usize = (TOKENS - 1536) * 4;
// Budget roughly 64 output tokens per compact claim. Each new line
// needs room for at least one claim even when its input is very short.
pub(super) const MAX_NEW_LINES: usize = TOKENS / 64;
/// How many lines before the new ones a request shows, and how long one may be.
const LEAD: usize = 2;
const LEAD_BYTES: usize = 2048;

fn overhead(row: &Said) -> usize {
    100 + source::cost(&row.speaker)
}

// A line left out of the request takes no space in it.
fn cost(row: &Said, lens: &Lens) -> usize {
    if lens.shows(row) {
        overhead(row) + source::cost(&lens.text(row, &row.text))
    } else {
        0
    }
}

pub struct Chunk<'a> {
    pub(super) lines: &'a [Said],
    pub(super) context: usize,
    pub(super) background: Option<usize>,
    pub(super) new: Range<usize>,
    pub(super) fiction: bool,
    // Only a single utterance too large to fit by itself needs a byte range.
    pub(crate) fragment: Option<Range<usize>>,
    pub(super) lens: Lens,
}

impl Chunk<'_> {
    // Capture the exact selection for the response, without re-partitioning
    // a long conversation for every leaf or rereading the journal.
    pub(crate) fn replay(&self) -> impl for<'a> Fn(&'a [Said]) -> Chunk<'a> + use<> {
        let context = self.context;
        let background = self.background;
        let new = self.new.clone();
        let fiction = self.fiction;
        let fragment = self.fragment.clone();
        let lens = self.lens.clone();
        move |lines| Chunk {
            lines,
            context,
            background,
            new: new.clone(),
            fiction,
            fragment: fragment.clone(),
            lens: lens.clone(),
        }
    }

    /// Put the lines that came just before this first chunk in front of it. They
    /// were read already and only clarify what "do that" refers to. At most two
    /// of them, so that an extraction costs no more than it did.
    pub(crate) fn lead(&self, before: &[Said]) -> Vec<Said> {
        debug_assert_eq!(self.new.start, 0);
        let new = self.new_lines();
        let mut used: usize = new.iter().map(|row| cost(row, &self.lens)).sum();
        let mut lead = Vec::new();
        for row in before.iter().rev().filter(|row| self.lens.shows(row)) {
            used += cost(row, &self.lens);
            if lead.len() == LEAD
                || row.session != new[0].session
                || self.lens.text(row, &row.text).len() > LEAD_BYTES
                || used > BUDGET
            {
                break;
            }
            lead.push(row.clone());
        }
        lead.reverse();
        lead
    }

    /// This first chunk in a snapshot that has `lead` more lines in front.
    pub(crate) fn behind<'a>(&self, snapshot: &'a [Said], lead: usize) -> Chunk<'a> {
        Chunk {
            lines: snapshot,
            context: 0,
            background: None,
            new: lead..lead + self.new.end,
            fiction: self.fiction,
            fragment: None,
            lens: self.lens.clone(),
        }
    }

    pub(super) fn claim_limit(&self) -> usize {
        // Short conversations can contain several facts per utterance.
        self.new.len().max(64)
    }

    pub(crate) fn partial(&self) -> Option<usize> {
        let end = self.fragment.as_ref()?.end;
        (end < self.new_lines()[0].text.len()).then_some(end)
    }

    pub(super) fn span(&self, i: usize) -> Range<usize> {
        self.fragment.clone().unwrap_or(0..self.lines[i].text.len())
    }

    pub(crate) fn context_lines(&self) -> impl Iterator<Item = &Said> {
        self.background
            .into_iter()
            .chain(self.context..self.new.start)
            .map(|i| &self.lines[i])
            .filter(|line| self.lens.shows(line))
    }

    /// Whether the request would show any line that a claim could cite.
    pub(crate) fn has_shown(&self) -> bool {
        self.new_lines().iter().any(|line| self.lens.shows(line))
    }

    /// Every line this chunk settles, including those the request leaves out.
    pub(crate) fn new_lines(&self) -> &[Said] {
        &self.lines[self.new.clone()]
    }
}

/// Line numbers include the already read prefix of the supplied snapshot.
pub fn chunks(lines: &[Said], already_read: usize, fiction: bool) -> Vec<Chunk<'_>> {
    grouped_chunks(lines, already_read, fiction, &[], &Lens::default())
}

pub(crate) fn grouped_chunks<'a>(
    lines: &'a [Said],
    already_read: usize,
    fiction: bool,
    groups: &[LineGroup],
    lens: &Lens,
) -> Vec<Chunk<'a>> {
    debug_assert!(groups.is_empty() || groups.len() == lines.len());
    let leaf = |i: usize| groups.get(i).map(|g| g.after_cut);
    let mut result = Vec::new();
    let mut start = already_read;
    let mut background = None;
    let mut scanned = 0;
    while let Some(first) = lines.get(start) {
        for (i, row) in lines[scanned..start].iter().enumerate() {
            if row.session != first.session || leaf(scanned + i) != leaf(start) {
                background = None;
            } else if row.speaker.is_empty() {
                background = Some(scanned + i);
            }
        }
        scanned = start;
        let mut used = cost(first, lens);
        if used > BUDGET {
            let limit = BUDGET.saturating_sub(overhead(first)).max(6);
            let mut from = 0;
            let mut bytes = 0;
            let mut push = |range| {
                result.push(Chunk {
                    lines,
                    context: start,
                    background: None,
                    new: start..start + 1,
                    fiction,
                    fragment: Some(range),
                    lens: lens.clone(),
                })
            };
            for (offset, c) in first.text.char_indices() {
                if bytes + charge(c) > limit {
                    push(from..offset);
                    from = offset;
                    bytes = 0;
                }
                bytes += charge(c);
            }
            push(from..first.text.len());
            start += 1;
            continue;
        }
        // Give the first turn priority over optional context. A turn can
        // span several assistant calls before the person speaks again.
        let mut end = start + 1;
        let limit = lines.len().min(start + MAX_NEW_LINES);
        while end < limit
            && !groups.is_empty()
            && lines[end].session == first.session
            && leaf(end) == leaf(start)
            && !lines[end].person
        {
            let extra = cost(&lines[end], lens);
            if used + extra > BUDGET {
                break;
            }
            used += extra;
            end += 1;
        }
        let mut context = start;
        let mut shown = 0;
        for row in lines[..start].iter().rev() {
            if shown == LEAD
                || row.session != first.session
                || leaf(context - 1) != leaf(start)
                || lens.shows(row) && lens.text(row, &row.text).len() > LEAD_BYTES
                || used + cost(row, lens) > BUDGET
            {
                break;
            }
            used += cost(row, lens);
            shown += usize::from(lens.shows(row));
            context -= 1;
        }
        let backdrop =
            background.filter(|&i| i < context && used + cost(&lines[i], lens) <= BUDGET);
        if let Some(i) = backdrop {
            used += cost(&lines[i], lens);
        }
        for row in &lines[end..limit] {
            if row.session != first.session || leaf(end) != leaf(start) {
                break;
            }
            used += cost(row, lens);
            if used > BUDGET {
                break;
            }
            end += 1;
        }
        // At a safety cap, back up to the last turn start. If a single
        // turn exceeds the cap, keep its call batches intact where possible.
        if let Some(next) = groups.get(end)
            && leaf(end) == leaf(start)
            && !lines[end].person
        {
            if let Some(i) = (start + 1..end).rfind(|&i| lines[i].person) {
                end = i;
            } else if groups[start] != *next {
                while groups[end - 1] == *next {
                    end -= 1;
                }
            }
        }
        result.push(Chunk {
            lines,
            context,
            new: start..end,
            fiction,
            background: backdrop,
            fragment: None,
            lens: lens.clone(),
        });
        start = end;
    }
    result
}
