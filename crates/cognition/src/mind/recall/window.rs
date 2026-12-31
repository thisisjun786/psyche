// SPDX-License-Identifier: AGPL-3.0-only
use super::{
    Evidence, Query, Quote, Ref,
    limits::{GAP, shares},
    record, wording,
};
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
fn adds(question: &str, visible: &str, rest: &str) -> bool {
    let (visible, rest) = (wording::words(visible), wording::words(rest));
    wording::subjects(question)
        .iter()
        .any(|forms| shares(forms, &rest) && !shares(forms, &visible))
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
                if cursor < a {
                    pieces.push(&line.text[cursor as usize..a as usize]);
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
                        if spent {
                            self.covered.insert(row.seq);
                        }
                    }
                }
                line.text = remainder;
            }
            self.ranges.insert(id.clone(), kept);
        }
        self.lines.retain(|_, line| !line.text.is_empty());
        for (&id, row) in &self.claims {
            if query.once && visible.contains_key(&record(id)) {
                self.covered.insert(id);
                continue;
            }
            let evidence = &row.claim.evidence;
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
