// SPDX-License-Identifier: AGPL-3.0-only
use super::{Evidence, Quote, Ref, limits::GAP};
use psyche_outlets::commit::Unsure;
use std::collections::BTreeMap;

impl Evidence {
    pub fn exclude(&mut self, given: &[Quote]) -> Result<(), Unsure> {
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
                cursor = cursor.max(b);
            }
            if visible.contains_key(id) {
                let remainder = pieces.join(GAP);
                for row in self.claims.values_mut() {
                    if row.claim.text == line.text
                        && row.claim.evidence.iter().any(|q| &q.line == id)
                    {
                        row.claim.text.clone_from(&remainder);
                    }
                }
                line.text = remainder;
            }
            self.ranges.insert(id.clone(), kept);
        }
        self.lines.retain(|_, line| !line.text.is_empty());
        for (&id, row) in &self.claims {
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
