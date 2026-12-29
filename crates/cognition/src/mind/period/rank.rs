// SPDX-License-Identifier: AGPL-3.0-only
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

/// Every number as written and in order. "1.5" is neither "5.1" nor "15".
fn amounts(text: &str) -> impl Iterator<Item = &str> {
    text.split_whitespace()
        .map(|w| w.trim_start_matches(['(', '"', '\'']))
        .map(|w| w.trim_end_matches(['.', ',', ';', ':', '!', '?', ')', '"', '\'']))
        .filter(|w| w.contains(char::is_numeric))
}

// Words that turn a statement around. "Don't" splits into "don" and "t".
fn negates(word: &str) -> bool {
    matches!(
        word,
        "no" | "not"
            | "never"
            | "none"
            | "neither"
            | "nor"
            | "cannot"
            | "without"
            | "t"
            | "longer"
            | "stopped"
            | "quit"
            | "former"
            | "formerly"
            | "hate"
            | "hates"
            | "hated"
            | "dislike"
            | "dislikes"
            | "disliked"
            | "avoid"
            | "avoids"
            | "refuse"
            | "refuses"
            | "안"
            | "못"
    ) || ["않", "없", "아니", "그만", "싫"]
        .iter()
        .any(|s| word.contains(s))
}

/// Where `name` stands in `text` as a word of its own. A Korean particle may follow
/// it directly, so only an ASCII name must also end there.
fn mention(text: &str, name: &str) -> Option<usize> {
    let mut found = text.match_indices(name).map(|(at, _)| at);
    found.find(|&at| {
        let before = text[..at].chars().next_back();
        let after = text[at + name.len()..].chars().next();
        !before.is_some_and(char::is_alphanumeric)
            && !(name.is_ascii() && after.is_some_and(|c| c.is_ascii_alphanumeric()))
    })
}

struct Topic {
    holder: String,
    names: BTreeSet<String>,
    terms: BTreeSet<String>,
    labels: BTreeSet<String>,
    fragments: BTreeSet<[char; 3]>,
    slot: Option<(String, String)>,
    object: Option<String>,
    /// Capitalized inside the sentence, so probably a name.
    proper: BTreeSet<String>,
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
        let object = c.relation.as_ref().map(|r| r.object.trim().to_lowercase());
        let proper = c
            .text
            .split(|c: char| !c.is_alphanumeric())
            .filter(|s| !s.is_empty())
            .skip(1)
            .filter(|s| s.chars().next().is_some_and(char::is_uppercase))
            .map(str::to_lowercase)
            .collect();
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
            object,
            proper,
        }
    }

    /// It names something the other statement does not mention at all.
    fn names_more(&self, other: &Self, text: &str) -> bool {
        let text = text.to_lowercase();
        self.names
            .iter()
            .any(|n| !other.names.contains(n) && mention(&text, n).is_none())
            || self.proper.iter().any(|n| mention(&text, n).is_none())
    }

    fn negations(&self) -> BTreeSet<&str> {
        let words = self.terms.iter().map(String::as_str);
        words.filter(|w| negates(w)).collect()
    }

    /// Names that both texts mention, in the order `text` gives them.
    /// "Ann paid Ben" is not "Ben paid Ann".
    fn name_order(&self, other: &Self, text: &str, second: &str) -> Vec<String> {
        let (text, second) = (text.to_lowercase(), second.to_lowercase());
        let names = [&self.names, &self.proper, &other.names, &other.proper];
        let names: BTreeSet<_> = names.into_iter().flatten().collect();
        let mut found: Vec<_> = names
            .into_iter()
            .filter(|n| mention(&second, n).is_some())
            .filter_map(|n| Some((mention(&text, n)?, n.clone())))
            .collect();
        found.sort();
        found.into_iter().map(|(_, n)| n).collect()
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

    /// Visible in the words: another name, number, negation or relation. Two
    /// statements that differ so are not one, however close their vectors.
    pub(super) fn differ(&self, pair: Pair<'_>) -> bool {
        let a = &self.rows[&pair.old.seq];
        let b = &self.rows[&pair.fresh.seq];
        let (old, fresh) = (&pair.old.claim.text, &pair.fresh.claim.text);
        a.negations() != b.negations()
            || amounts(old).ne(amounts(fresh))
            || a.object
                .as_ref()
                .zip(b.object.as_ref())
                .is_some_and(|(x, y)| x != y || a.slot != b.slot)
            || a.names_more(b, fresh)
            || b.names_more(a, old)
            || a.name_order(b, old, fresh) != b.name_order(a, fresh, old)
    }

    /// How strongly two statements look like one slot with two values. A
    /// shared relation outranks any number of shared words.
    pub(super) fn clash(&self, pair: Pair<'_>) -> Option<(bool, usize)> {
        let a = &self.rows[&pair.old.seq];
        let b = &self.rows[&pair.fresh.seq];
        let shared = a.terms.intersection(&b.terms).count();
        let all = a.terms.union(&b.terms).count();
        if a.slot.is_some() && a.slot == b.slot && a.object != b.object {
            return Some((true, shared));
        }
        let turned = a.terms.symmetric_difference(&b.terms).any(|w| negates(w));
        // The same two ends, joined the opposite way.
        let ends = |t: &Topic| Some((t.slot.as_ref()?.0.clone(), t.object.clone()?));
        if turned && ends(a).is_some() && ends(a) == ends(b) {
            return Some((true, shared));
        }
        // Extra detail alone is no conflict, unless it is a negation.
        let swapped = shared < a.terms.len() && shared < b.terms.len();
        (shared >= 2 && shared * 3 >= all && (swapped || turned)).then_some((false, shared))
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
