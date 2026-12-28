// SPDX-License-Identifier: MIT
//! Count each piece of evidence once, then credit it for the parts of a
//! question that better hits leave out.
//! "How far were the canal, hill and lake runs?" needs one entry for each.
//! Overall similarity prefers several entries about the best matching part.
use super::{
    Path, Query, Ranked, Ranking, Status,
    bridge::{Hydrated, hydrate},
    until, wording,
};
use crate::mind::{claim::Ref, ports::Item};
use std::{
    collections::{BTreeMap, HashMap},
    time::Instant,
};

/// Hits to look through. A part no hit here mentions stays open.
const HITS: usize = 32;

/// A statement and the line it was drawn from are one piece of evidence.
/// Paths often find one of each, which splits its votes and lets an entry
/// that matches weakly everywhere pass it. Each takes the best of them.
fn gather(ranking: &mut Ranking, texts: &HashMap<&Item, &Hydrated>) {
    let mut votes = BTreeMap::<&[Ref], BTreeMap<Path, u32>>::new();
    let lines = |hit: &Ranked| {
        let lines = texts.get(&hit.item)?.lines.as_slice();
        (!lines.is_empty()).then_some(lines)
    };
    for hit in &ranking.hits {
        let Some(lines) = lines(hit) else { continue };
        let best = votes.entry(lines).or_default();
        for (path, rank) in &hit.ranks {
            best.entry(*path)
                .and_modify(|old| *old = (*old).min(*rank))
                .or_insert(*rank);
        }
    }
    for hit in &mut ranking.hits {
        if let Some(best) = lines(hit).and_then(|lines| votes.get(lines)) {
            hit.ranks.clone_from(best);
            hit.score = hit.ranks.values().copied().map(Ranked::contribution).sum();
        }
    }
    ranking.hits.sort_by(|a, b| b.score.total_cmp(&a.score));
}

pub(super) async fn credit(
    view: &dyn crate::mind::ports::View,
    q: &Query<'_>,
    ranking: &mut Ranking,
    deadline: Instant,
) {
    let mut open = wording::subjects(q.question);
    if ranking.hits.len() < 2 {
        return;
    }
    let items: Vec<_> = ranking.hits.iter().map(|hit| hit.item.clone()).collect();
    let texts = match until(deadline, hydrate(view, q, &items)).await {
        Some(Ok(texts)) => texts,
        other => {
            let status = match other {
                Some(Err(error)) => Status::Failed(error.0),
                _ => Status::Late,
            };
            ranking.paths.insert(Path::Cover, status);
            return;
        }
    };
    let texts: HashMap<_, _> = texts.iter().map(|text| (&text.item, text)).collect();
    gather(ranking, &texts);
    if open.len() < 2 {
        return;
    }
    ranking.paths.insert(Path::Cover, Status::Complete);
    let mut rank = 0;
    for hit in ranking.hits.iter_mut().take(HITS) {
        let Some(said) = texts.get(&hit.item) else {
            continue;
        };
        let words: std::collections::HashSet<_> = said
            .text
            .split(|c: char| !c.is_alphanumeric())
            .map(str::to_lowercase)
            .collect();
        let before = open.len();
        open.retain(|forms| !forms.iter().any(|form| words.contains(form)));
        if open.len() < before {
            rank += 1;
            hit.ranks.insert(Path::Cover, rank);
            hit.score = hit.ranks.values().copied().map(Ranked::contribution).sum();
        }
    }
    // Stable, so hits without the credit keep their order.
    ranking.hits.sort_by(|a, b| b.score.total_cmp(&a.score));
}
