// SPDX-License-Identifier: AGPL-3.0-only
use super::{
    Evidence, Query, Quote, Ref,
    limits::{GAP, shares},
    record, wording,
};
use crate::mind::ports::{ACTION, Said};
use psys_outlets::commit::Unsure;
use std::collections::BTreeMap;

/// The whole statement of a record, for a note that shows it.
pub(super) fn told(seq: u64, text: &str) -> Quote {
    Quote {
        line: record(seq),
        start: 0,
        end: u32::try_from(text.len()).unwrap_or(u32::MAX),
    }
}

/// Whether the rest of an original answers a part of the question that its
/// visible part does not mention. It was found by the words of the whole.
pub(super) fn adds(question: &str, visible: &str, rest: &str) -> bool {
    let (visible, rest) = (wording::words(visible), wording::words(rest));
    wording::subjects(question)
        .iter()
        .any(|forms| shares(forms, &rest) && !shares(forms, &visible))
}

/// Whether a piece of a text still says something once the rest is cut out of
/// it. A full stop between two quotes does not. An emoji does.
fn says_something(piece: &str) -> bool {
    const MARKS: &str = "…·、。，！？：；「」『』《》〈〉【】（）“”‘’–—〜～";
    piece
        .chars()
        .any(|c| !(c.is_whitespace() || c.is_ascii_punctuation() || MARKS.contains(c)))
}

impl Evidence {
    pub fn exclude(&mut self, query: &Query<'_>) -> Result<(), Unsure> {
        let given = query.given;
        let mut visible = BTreeMap::<&Ref, Vec<(u32, u32)>>::new();
        for q in given {
            if q.start < q.end {
                visible.entry(&q.line).or_default().push((q.start, q.end));
            }
        }
        for spans in visible.values_mut() {
            spans.sort_unstable();
        }
        if query.once {
            // The conversation still shows what was drawn from these.
            let told = self.claims.iter().filter(|(id, row)| {
                visible.contains_key(&record(**id)) && row.claim.derived_from.is_empty()
            });
            for row in told.map(|(_, row)| row) {
                for quote in &row.claim.evidence {
                    let more = |line: &Said| adds(query.question, &row.claim.text, &line.text);
                    if !visible.contains_key(&quote.line)
                        && self.lines.get(&quote.line).is_some_and(|line| !more(line))
                    {
                        self.lines.remove(&quote.line);
                    }
                }
            }
        }
        for (id, line) in &mut self.lines {
            let end = u32::try_from(line.text.len())
                .map_err(|_| Unsure("line exceeds quote address space".into()))?;
            let mut cursor = 0;
            let mut pieces = Vec::new();
            let mut kept = Vec::new();
            let mut shown = Vec::new();
            for (a, b) in visible
                .get(id)
                .into_iter()
                .flatten()
                .copied()
                .chain([(end, end)])
            {
                if line.text.get(a as usize..b as usize).is_none() {
                    return Err(Unsure("invalid visible UTF-8 range".into()));
                }
                let piece = line.text.get(cursor as usize..a as usize).unwrap_or("");
                // An original that nobody has seen stays whole, whatever it says.
                if !piece.is_empty() && (!visible.contains_key(id) || says_something(piece)) {
                    pieces.push(piece);
                    kept.push(Quote {
                        line: id.clone(),
                        start: cursor,
                        end: a,
                    });
                }
                shown.push(&line.text[a as usize..b as usize]);
                cursor = cursor.max(b);
            }
            if visible.contains_key(id) {
                let mut remainder = pieces.join(GAP);
                // A short rest completes a sentence and costs little. A long
                // one would return in pieces on every message.
                let spent = query.once
                    && remainder.chars().nth(query.limits.preview_chars).is_some()
                    && !adds(query.question, &shown.join(GAP), &remainder);
                if spent {
                    remainder.clear();
                    kept.clear();
                }
                for row in self.claims.values_mut() {
                    if row.claim.text == line.text
                        && row.claim.evidence.iter().any(|q| &q.line == id)
                    {
                        row.claim.text.clone_from(&remainder);
                        if remainder.is_empty() {
                            self.covered.insert(row.seq);
                        }
                    }
                }
                line.text = remainder;
            }
            self.ranges.insert(id.clone(), kept);
        }
        self.lines.retain(|_, line| !line.text.is_empty());
        for q in query.corrected {
            if let Some(spans) = visible.get_mut(&q.line) {
                spans.retain(|span| *span != (q.start, q.end));
            }
        }
        for (&id, row) in &self.claims {
            if query.once && visible.contains_key(&record(id)) {
                self.covered.insert(id);
                continue;
            }
            let evidence = &row.claim.evidence;
            // A long result is cut before the model reads it. A statement drawn
            // from it a moment ago is still no news in this conversation.
            let printed_here = query.once
                && row.claim.holder.starts_with(ACTION)
                && evidence.iter().any(|q| visible.contains_key(&q.line));
            if printed_here {
                self.covered.insert(id);
                continue;
            }
            if !evidence.is_empty()
                && evidence.iter().all(|q| {
                    let Some(ranges) = visible.get(&q.line) else {
                        return false;
                    };
                    let mut cursor = q.start;
                    for &(start, end) in ranges {
                        if start > cursor {
                            break;
                        }
                        cursor = cursor.max(end);
                    }
                    q.start < q.end && cursor >= q.end
                })
            {
                self.covered.insert(id);
            }
        }
        Ok(())
    }
}
