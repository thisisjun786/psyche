// SPDX-License-Identifier: AGPL-3.0-only
use super::{Kept, Ref, Sentence, Standing, Verdict, record};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub(super) struct Groups {
    pub folded: BTreeSet<Ref>,
    // Additional wordings point to the one record counted in event totals.
    pub retellings: BTreeMap<u64, u64>,
}

pub(super) fn fold<'a>(rows: &mut Vec<&Kept>, known: impl Iterator<Item = &'a Verdict>) -> Groups {
    let by_ref: BTreeMap<_, _> = rows.iter().map(|k| (record(k.seq), k.seq)).collect();
    let mut links: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
    let mut link = |a, b| {
        links.entry(a).or_default().push(b);
        links.entry(b).or_default().push(a);
    };
    for k in rows.iter() {
        for &id in &k.repeats {
            if by_ref.contains_key(&record(id)) {
                link(k.seq, id);
            }
        }
    }
    for v in known {
        if v.standing == Standing::Repeats
            && let (Some(&a), Some(&b)) = (by_ref.get(&v.earlier), by_ref.get(&v.later))
        {
            link(a, b);
        }
    }

    // Follow the whole component, including links through different wordings.
    let mut groups = Groups::default();
    let mut roots = BTreeMap::new();
    let mut seen = BTreeSet::new();
    rows.retain(|k| {
        if !links.contains_key(&k.seq) {
            return true;
        }
        if !roots.contains_key(&k.seq) {
            let mut stack = vec![k.seq];
            while let Some(id) = stack.pop() {
                if roots.insert(id, k.seq).is_none() {
                    stack.extend(&links[&id]);
                }
            }
        }
        let root = roots[&k.seq];
        let words: Vec<_> = k.claim.text.split_whitespace().collect();
        if !seen.insert((root, words)) {
            groups.folded.insert(record(k.seq));
            return false;
        }
        if root != k.seq {
            groups.retellings.insert(k.seq, root);
        }
        true
    });
    groups
}

impl Groups {
    // Keep the first five and latest wording. A gap cites every intervening
    // record so it can be read through trace and withdrawn independently.
    pub fn gaps(&self, ordered: &[&Kept]) -> BTreeMap<u64, Sentence> {
        const LIMIT: usize = 6;
        let mut gaps = BTreeMap::new();
        if self.retellings.len() < LIMIT {
            return gaps;
        }
        let mut groups: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for k in ordered {
            let root = self.retellings.get(&k.seq).copied().unwrap_or(k.seq);
            groups.entry(root).or_default().push(k.seq);
        }
        for group in groups.values() {
            if group.len() > LIMIT {
                let omitted = &group[LIMIT - 1..group.len() - 1];
                gaps.insert(
                    omitted[0],
                    Sentence {
                        text: format!("{} additional reports (see sources)", omitted.len()),
                        ids: omitted.iter().copied().collect(),
                    },
                );
            }
        }
        gaps
    }
}
