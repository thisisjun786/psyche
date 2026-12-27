// SPDX-License-Identifier: MIT
//! Rank within the host's neighbourhood. It can include semantic hits, but
//! Material carries neither per-seed scores nor vectors.
use super::{Claim, Decision, Kept, Pair};
use std::collections::{BTreeMap, BTreeSet};

const PER_FRESH: usize = 4;

fn words(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase)
}

struct Topic {
    holder: String,
    names: BTreeSet<String>,
    terms: BTreeSet<String>,
    labels: BTreeSet<String>,
    fragments: BTreeSet<[char; 3]>,
    slot: Option<(String, String)>,
}

impl Topic {
    fn new(c: &Claim) -> Self {
        let holder = c.holder.trim().to_lowercase();
        let names: BTreeSet<_> = c
            .about
            .iter()
            .chain(c.relation.iter().flat_map(|r| [&r.subject, &r.object]))
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty() && *s != holder)
            .collect();
        let mut terms: BTreeSet<_> = words(&c.text)
            .chain(names.iter().flat_map(|s| words(s)))
            .collect();
        for word in words(&holder) {
            terms.remove(&word);
        }
        let labels = names
            .iter()
            .flat_map(|s| words(s))
            .filter(|w| terms.contains(w) && w.chars().count() >= 4)
            .collect();
        let slot = c
            .relation
            .as_ref()
            .map(|r| {
                (
                    r.subject.trim().to_lowercase(),
                    r.predicate.trim().to_lowercase(),
                )
            })
            .filter(|(s, p)| !s.is_empty() && !p.is_empty());
        // Whitespace need not delimit words. Retain short shared sequences
        // in non-ASCII text even when inflection changes both word endings.
        let mut fragments = BTreeSet::new();
        if !c.text.is_ascii() {
            let text = c.text.to_lowercase().replace(&holder, "");
            let chars: Vec<_> = text.chars().filter(|c| c.is_alphanumeric()).collect();
            for w in chars.windows(3).filter(|w| w.iter().all(|c| !c.is_ascii())) {
                fragments.insert([w[0], w[1], w[2]]);
            }
        }
        Self {
            holder,
            names,
            terms,
            labels,
            fragments,
            slot,
        }
    }
}

pub(super) struct Topics {
    rows: BTreeMap<u64, Topic>,
    frequency: BTreeMap<String, usize>,
}

impl Topics {
    pub(super) fn new<'a>(rows: impl Iterator<Item = &'a Kept>) -> Self {
        let mut frequency = BTreeMap::new();
        let rows = rows
            .map(|row| {
                let topic = Topic::new(&row.claim);
                for word in &topic.terms {
                    *frequency.entry(word.clone()).or_default() += 1;
                }
                (row.seq, topic)
            })
            .collect();
        Self { rows, frequency }
    }

    fn score(&self, pair: Pair<'_>) -> (bool, bool, usize, usize) {
        let a = &self.rows[&pair.old.seq];
        let b = &self.rows[&pair.fresh.seq];
        let same = pair.old.claim.text.trim() == pair.fresh.claim.text.trim();
        let slot = a.slot.is_some() && a.slot == b.slot;
        let shared = a.names.intersection(&b.names).count();
        // Include compounds and names that appear only in the other text.
        let named = |x: &Topic, y: &Topic| {
            x.names.iter().any(|n| {
                n.chars().count() >= 2
                    && (y.terms.contains(n)
                        || (!n.contains(char::is_numeric) && y.names.iter().any(|s| s.contains(n))))
            })
        };
        // A reciprocal account can swap speaker and subject.
        let reciprocal = |x: &Topic, y: &Topic| {
            x.names.contains(&y.holder)
                && (y.names.contains(&x.holder) || y.terms.contains(&x.holder))
        };
        let names = shared * 2
            + usize::from(
                reciprocal(a, b)
                    || reciprocal(b, a)
                    || named(a, b)
                    || named(b, a)
                    || !a.labels.is_disjoint(&b.terms)
                    || !b.labels.is_disjoint(&a.terms),
            );
        // Local document frequency discounts boilerplate without a stop list.
        let overlap = a
            .terms
            .intersection(&b.terms)
            .filter(|w| self.frequency[*w] * 2 <= self.rows.len().max(4))
            .map(|w| w.chars().count().saturating_sub(3))
            .sum::<usize>();
        let dense = a
            .terms
            .intersection(&b.terms)
            .filter(|s| s.chars().count() >= 3)
            .count()
            >= 4
            || a.fragments.intersection(&b.fragments).count() >= 2;
        (
            same,
            slot,
            names,
            if dense || overlap >= 4 {
                overlap.max(1)
            } else {
                0
            },
        )
    }

    pub(super) fn select<'a>(
        &self,
        pairs: impl Iterator<Item = Pair<'a>>,
    ) -> Vec<(Pair<'a>, Option<Decision>)> {
        let mut result = Vec::new();
        let mut ranked = Vec::new();
        for pair in pairs {
            let mut decision = pair.settle();
            if decision.is_none() {
                let score = self.score(pair);
                if score == (false, false, 0, 0) {
                    decision = Some(Decision::Unrelated);
                } else {
                    ranked.push((score, super::reported(pair.old), result.len()));
                }
            }
            result.push((pair, decision));
        }
        ranked.sort_unstable();
        for (_, _, index) in ranked.into_iter().rev().skip(PER_FRESH) {
            result[index].1 = Some(Decision::Unrelated);
        }
        result
    }
}
