// SPDX-License-Identifier: AGPL-3.0-only
use super::{Owner, Ref, Unsure, View, sequence};
use crate::mind::ports::Said;
use psyche_outlets::past::Of;
use std::collections::{BTreeMap, BTreeSet};

/// Sorted, distinct references only. A missing or withdrawn target still
/// identifies the shared origin of its surviving copies.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Roots {
    pub sources: Vec<Ref>,
    pub roots: Vec<Ref>,
    /// Roots without a confirmed original, including cycles and missing lines.
    pub unknown: usize,
}

/// Trace the standing evidence of one claim, without following replacements
/// or including neighboring lines. Each frontier takes one view read.
pub async fn roots(view: &dyn View, owner: &Owner, seq: u64) -> Result<Roots, Unsure> {
    let mut seen = BTreeSet::from([seq]);
    let mut claims = vec![seq];
    let mut quotes = BTreeSet::new();
    while !claims.is_empty() {
        let rows = view.claims(owner, &claims).await?;
        claims.clear();
        for row in rows {
            quotes.extend(row.claim.evidence.into_iter().map(|q| q.line));
            claims.extend(
                row.claim
                    .derived_from
                    .iter()
                    .filter_map(sequence)
                    .filter(|n| seen.insert(*n)),
            );
        }
    }
    let lines = view_lines(view, owner, &quotes).await?;
    let origins = Origins::follow(view, owner, &lines, &quotes, |_| true).await?;
    let roots = origins.distinct(&quotes);
    quotes.extend(origins.links.into_values());
    // Neither end of an Of edge asserts originality. The current outlet
    // has no positive assertion of an independent witness.
    Ok(Roots {
        sources: quotes.into_iter().collect(),
        unknown: roots.len(),
        roots,
    })
}

pub(super) async fn view_lines(
    view: &dyn View,
    owner: &Owner,
    refs: &BTreeSet<Ref>,
) -> Result<BTreeMap<Ref, Said>, Unsure> {
    if refs.is_empty() {
        return Ok(BTreeMap::new());
    }
    let batch: Vec<_> = refs.iter().cloned().collect();
    Ok(view
        .lines(owner, &batch, 0)
        .await?
        .into_iter()
        .map(|l| (l.source.clone(), l))
        .collect())
}

fn parent(line: &Said) -> Option<Ref> {
    match line.of.as_ref()? {
        Of::Copy(s) | Of::Relay(s) => Some(s.into()),
    }
}

#[derive(Default)]
pub(super) struct Origins {
    links: BTreeMap<Ref, Ref>,
    ends: BTreeMap<Ref, Ref>,
}

impl Origins {
    pub(super) async fn follow<'a>(
        view: &dyn View,
        owner: &Owner,
        lines: &BTreeMap<Ref, Said>,
        cited: impl IntoIterator<Item = &'a Ref>,
        visible: impl Fn(&Said) -> bool,
    ) -> Result<Self, Unsure> {
        let mut result = Self::default();
        let mut pending: BTreeSet<_> = cited
            .into_iter()
            .filter(|id| lines.contains_key(*id))
            .cloned()
            .collect();
        let mut seen = BTreeSet::new();
        while !pending.is_empty() {
            let frontier = std::mem::take(&mut pending);
            let missing = frontier
                .iter()
                .filter(|id| !lines.contains_key(*id))
                .cloned()
                .collect();
            let layer = view_lines(view, owner, &missing).await?;
            seen.extend(frontier.iter().cloned());
            for line in frontier
                .iter()
                .filter_map(|id| lines.get(id).or_else(|| layer.get(id)))
                .filter(|l| visible(l))
            {
                if let Some(target) = parent(line) {
                    if !seen.contains(&target) {
                        pending.insert(target.clone());
                    }
                    result.links.insert(line.source.clone(), target);
                }
            }
        }
        for start in result.links.keys() {
            let mut current = start;
            let mut path = Vec::new();
            let mut positions = BTreeMap::new();
            let end = loop {
                if let Some(known) = result.ends.get(current) {
                    break known;
                }
                let Some(next) = result.links.get(current) else {
                    break current;
                };
                if let Some(index) = positions.insert(current, path.len()) {
                    // All paths entering a cycle use its smallest reference.
                    break path[index..].iter().copied().min().unwrap_or(current);
                }
                path.push(current);
                current = next;
            }
            .clone();
            for id in path {
                result.ends.insert(id.clone(), end.clone());
            }
        }
        Ok(result)
    }

    pub(super) fn distinct<'a>(&self, refs: impl IntoIterator<Item = &'a Ref>) -> Vec<Ref> {
        refs.into_iter()
            .map(|r| self.ends.get(r).unwrap_or(r).clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }
}
