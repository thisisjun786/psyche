// SPDX-License-Identifier: AGPL-3.0-only
use super::{Document, Hit, Index, Item, Scope, Span, time::Interval};
use crate::mind::korean::stem;

/// Every word without its Korean particles, for both the index and a question.
pub(super) fn tokens(text: &str) -> Vec<String> {
    let mut words: Vec<_> = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(|word| stem(&word.to_lowercase()).to_owned())
        .collect();
    words.sort_unstable();
    words.dedup();
    words
}

pub(super) fn norm(vector: &[f32]) -> f64 {
    vector
        .iter()
        .map(|&v| f64::from(v).powi(2))
        .sum::<f64>()
        .sqrt()
}

// Partition before sorting. Only winning items need owned copies of line IDs.
pub(super) fn best<'a>(scores: impl Iterator<Item = (&'a Item, f64)>, limit: usize) -> Vec<Hit> {
    if limit == 0 {
        return Vec::new();
    }
    let mut candidates: Vec<_> = scores.collect();
    let order = |a: &(&Item, f64), b: &(&Item, f64)| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(b.0));
    if candidates.len() > limit {
        candidates.select_nth_unstable_by(limit, order);
        candidates.truncate(limit);
    }
    candidates.sort_unstable_by(order);
    candidates
        .into_iter()
        .map(|(item, score)| Hit {
            item: item.clone(),
            score: score as f32,
        })
        .collect()
}

/// Which of an item's two vectors a question is compared with.
#[derive(Clone, Copy)]
pub(super) enum Space {
    Main,
    Shadow,
}

impl Document {
    fn vector(&self, space: Space) -> Option<(&[f32], f64)> {
        match space {
            Space::Main => Some((&self.vector, self.norm)),
            Space::Shadow => self.shadow.as_ref().map(|(v, norm)| (&**v, *norm)),
        }
    }
}

impl Index {
    pub(super) fn scoped(&self, scope: Scope) -> impl Iterator<Item = (&Document, Interval)> {
        self.docs
            .iter()
            .flatten()
            .filter_map(move |doc| Some((doc, self.visible(doc, scope)?)))
    }

    pub(super) fn meaning(
        &self,
        vector: &[f32],
        space: Space,
        scope: Scope,
        limit: usize,
    ) -> Vec<Hit> {
        let length = norm(vector);
        if length <= 0.0 || !length.is_finite() {
            return Vec::new();
        }
        best(
            self.scoped(scope).filter_map(|(doc, _)| {
                let (stored, norm) = doc.vector(space)?;
                if stored.len() != vector.len() || norm <= 0.0 || !norm.is_finite() {
                    return None;
                }
                let dot: f64 = stored
                    .iter()
                    .zip(vector)
                    .map(|(&x, &y)| f64::from(x) * f64::from(y))
                    .sum();
                Some((&doc.item, (dot / (norm * length)).clamp(-1.0, 1.0)))
            }),
            limit,
        )
    }

    pub(super) fn words(&self, query: &str, scope: Scope, limit: usize) -> Vec<Hit> {
        let terms = tokens(query);
        if limit == 0 || !terms.iter().any(|t| self.words.contains_key(t)) {
            return Vec::new();
        }
        // The corpus for IDF is the snapshot too. A future or withdrawn
        // occurrence must not change the weight of a word in an older query.
        let mut scores = vec![0.0; self.docs.len()];
        let mut count = 0.0_f64;
        for (doc, score) in self.docs.iter().zip(&mut scores) {
            if doc
                .as_ref()
                .is_some_and(|d| self.visible(d, scope).is_some())
            {
                count += 1.0;
            } else {
                *score = -1.0;
            }
        }
        for term in terms {
            let Some(postings) = self.words.get(&term) else {
                continue;
            };
            let df = postings.iter().filter(|&&id| scores[id] >= 0.0).count();
            // Words in most entries, such as articles, must not outvote a
            // rare one. The weight stays positive for any frequency.
            let df = df as f64;
            let weight = (1.0 + (count - df + 0.5) / (df + 0.5)).ln();
            for &id in postings {
                if scores[id] >= 0.0 {
                    scores[id] += weight;
                }
            }
        }
        best(
            self.docs
                .iter()
                .zip(scores)
                .filter_map(|(doc, score)| (score > 0.0).then_some((&doc.as_ref()?.item, score))),
            limit,
        )
    }

    pub(super) fn time(&self, span: Span, scope: Scope, limit: usize) -> Vec<Hit> {
        let Some(target) = Interval::span(span) else {
            return Vec::new();
        };
        best(
            self.scoped(scope)
                .map(|(doc, when)| (&doc.item, 1.0 / (1.0 + when.distance(target) as f64))),
            limit,
        )
    }
}
