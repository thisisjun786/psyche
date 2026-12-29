// SPDX-License-Identifier: AGPL-3.0-only
use crate::mind::ports::Said;
use psyche_outlets::past::LineGroup;
use std::ops::Range;

// Match the host's four-byte approximation, reserving 1K tokens for the
// instructions and schema. Charge JSON escapes and multibyte prose separately.
const TOKENS: usize = 16_384;
const BUDGET: usize = (TOKENS - 1024) * 4;
// Budget roughly 64 output tokens per compact claim. Each new line
// needs room for at least one claim even when its input is very short.
const MAX_NEW_LINES: usize = TOKENS / 64;

fn weight(c: char) -> usize {
    match c {
        '"' | '\\' | '\n' | '\r' | '\t' => 2,
        '\0'..='\x1f' => 6,
        c if c.is_ascii() => 1,
        _ => 4,
    }
}

fn overhead(row: &Said) -> usize {
    100 + row.speaker.chars().map(weight).sum::<usize>()
}

fn cost(row: &Said) -> usize {
    overhead(row) + row.text.chars().map(weight).sum::<usize>()
}

pub struct Chunk<'a> {
    pub(super) lines: &'a [Said],
    pub(super) context: usize,
    pub(super) background: Option<usize>,
    pub(super) new: Range<usize>,
    pub(super) fiction: bool,
    // Only a single utterance too large to fit by itself needs a byte range.
    pub(crate) fragment: Option<Range<usize>>,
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
        move |lines| Chunk {
            lines,
            context,
            background,
            new: new.clone(),
            fiction,
            fragment: fragment.clone(),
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
    }

    pub(crate) fn new_lines(&self) -> &[Said] {
        &self.lines[self.new.clone()]
    }
}

/// Line numbers include the already read prefix of the supplied snapshot.
pub fn chunks(lines: &[Said], already_read: usize, fiction: bool) -> Vec<Chunk<'_>> {
    grouped_chunks(lines, already_read, fiction, &[])
}

pub(crate) fn grouped_chunks<'a>(
    lines: &'a [Said],
    already_read: usize,
    fiction: bool,
    groups: &[LineGroup],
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
        let mut used = cost(first);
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
                })
            };
            for (offset, c) in first.text.char_indices() {
                if bytes + weight(c) > limit {
                    push(from..offset);
                    from = offset;
                    bytes = 0;
                }
                bytes += weight(c);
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
            let extra = cost(&lines[end]);
            if used + extra > BUDGET {
                break;
            }
            used += extra;
            end += 1;
        }
        let mut context = start;
        for row in lines[..start].iter().rev().take(2) {
            if row.session != first.session
                || leaf(context - 1) != leaf(start)
                || row.text.len() > 2048
                || used + cost(row) > BUDGET
            {
                break;
            }
            used += cost(row);
            context -= 1;
        }
        let backdrop = background.filter(|&i| i < context && used + cost(&lines[i]) <= BUDGET);
        if let Some(i) = backdrop {
            used += cost(&lines[i]);
        }
        for row in &lines[end..limit] {
            if row.session != first.session || leaf(end) != leaf(start) {
                break;
            }
            used += cost(row);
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
        });
        start = end;
    }
    result
}
