// SPDX-License-Identifier: AGPL-3.0-only
//! Credit evidence for the parts of a question that better hits leave out.
//! "How far were the canal, hill and lake runs?" needs one entry for each.
//! Overall similarity prefers several entries about the best matching part.
use super::{Path, Query, Ranked, Ranking, Status, bridge::hydrate, until, wording};
use crate::mind::korean::stem;
use std::time::Instant;

/// Hits to look through. A part no hit here mentions stays open.
const HITS: usize = 32;

pub(super) async fn credit(
    view: &dyn crate::mind::ports::View,
    q: &Query<'_>,
    ranking: &mut Ranking,
    deadline: Instant,
) {
    let mut open = wording::subjects(q.question);
    if open.len() < 2 || ranking.hits.len() < 2 {
        return;
    }
    let items: Vec<_> = ranking
        .hits
        .iter()
        .take(HITS)
        .map(|hit| hit.item.clone())
        .collect();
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
    ranking.paths.insert(Path::Cover, Status::Complete);
    let mut rank = 0;
    for hit in ranking.hits.iter_mut().take(HITS) {
        let Some(said) = texts.iter().find(|t| t.item == hit.item) else {
            continue;
        };
        let words: std::collections::HashSet<_> = said
            .text
            .split(|c: char| !c.is_alphanumeric())
            .map(|word| stem(&word.to_lowercase()).to_owned())
            .collect();
        let before = open.len();
        open.retain(|forms| !forms.iter().any(|form| words.contains(stem(form))));
        if open.len() < before {
            rank += 1;
            hit.ranks.insert(Path::Cover, rank);
            hit.score = hit.ranks.values().copied().map(Ranked::contribution).sum();
        }
    }
    // Stable, so hits without the credit keep their order.
    ranking.hits.sort_by(|a, b| b.score.total_cmp(&a.score));
}
