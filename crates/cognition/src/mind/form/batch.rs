// SPDX-License-Identifier: MIT
use crate::mind::ports::Said;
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

/// One world per call. Session boundaries are hard stops. A caller may
/// supply a smaller slice at a compaction boundary. Line numbers are one-based
/// within the supplied snapshot, including the already read prefix.
pub fn chunks(lines: &[Said], already_read: usize, fiction: bool) -> Vec<Chunk<'_>> {
    let mut result = Vec::new();
    let mut start = already_read;
    let mut background = None;
    let mut scanned = 0;
    while let Some(first) = lines.get(start) {
        for (i, row) in lines[scanned..start].iter().enumerate() {
            if row.session != first.session {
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
        let mut context = start;
        for row in lines[..start].iter().rev().take(2) {
            if row.session != first.session || row.text.len() > 2048 || used + cost(row) > BUDGET {
                break;
            }
            used += cost(row);
            context -= 1;
        }
        let backdrop = background.filter(|&i| i < context && used + cost(&lines[i]) <= BUDGET);
        if let Some(i) = backdrop {
            used += cost(&lines[i]);
        }
        let mut end = start + 1;
        for row in lines[end..].iter().take(MAX_NEW_LINES - 1) {
            if row.session != first.session {
                break;
            }
            used += cost(row);
            if used > BUDGET {
                break;
            }
            end += 1;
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
