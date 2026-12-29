// SPDX-License-Identifier: AGPL-3.0-only
//! Entries inside the period a question asks about. All of them fit it, so
//! relevance decides which ones a limit keeps, never the order of storage.
use super::{
    Query, Ranked, hints,
    parallel::{both, until},
    wording,
};
use crate::mind::{
    claim::Span,
    ports::{Hit, Item, Scope, View},
};
use std::{collections::BTreeMap, time::Instant};

/// One place in this many goes to the asked period after reranking.
const SHARE: usize = 3;
/// Entries that this may lift above better judged ones.
const LIFTED: usize = 4;

/// A search by time scores an entry inside the span 1, and one outside less.
/// [`merge`] adds the relevance of those inside.
pub(super) fn holds(hit: &Hit) -> bool {
    hit.score >= 1.0
}

/// The period to search, or `None` if the caller's own window excludes it.
fn overlap(window: Option<Span>, span: Span) -> Option<Span> {
    let window = window.unwrap_or_default();
    let from = window.from.max(span.from);
    let to = match (window.to, span.to) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    (from.is_none() || to.is_none() || from < to).then_some(Span { from, to })
}

/// Entries inside the span, the most relevant to the question first. This
/// only improves on the search by time, so it must not cost that search its
/// result. It gives up early, and an error leaves out its own votes. The same
/// error also reaches the caller through the search of all periods.
///
/// Empty for a question about the period as a whole. Everything inside it is
/// an answer then, not only what resembles the question or repeats its date.
pub(super) async fn relevant(
    view: &dyn View,
    q: &Query<'_>,
    span: Span,
    limit: usize,
    deadline: Instant,
) -> Vec<Hit> {
    let topic = hints::topic(q.question, q.now, q.utc_offset_min);
    let (Some(topic), Some(within)) = (topic, overlap(q.scope.within, span)) else {
        return vec![];
    };
    let terms = wording::terms(&topic);
    let scope = Scope {
        within: Some(within),
        ..q.scope
    };
    let now = crate::mind::now();
    let by = now + deadline.saturating_duration_since(now) / 2;
    let words = until(by, view.by_words(q.owner, &terms, scope, limit));
    let meaning = until(by, async {
        if q.vector.is_empty() {
            return Ok(vec![]);
        }
        view.by_meaning(q.owner, q.vector, scope, limit).await
    });
    let (words, meaning) = both(words, meaning).await;
    let mut votes = BTreeMap::<Item, f64>::new();
    for hits in [words, meaning].into_iter().flatten().flatten() {
        let mut place = 0;
        for group in hits.chunk_by(|a, b| a.score == b.score) {
            // Matching exactly as well as a hundred others singles nothing out.
            place += group.len() as u32;
            for hit in group {
                *votes.entry(hit.item.clone()).or_default() += Ranked::contribution(place);
            }
        }
    }
    let mut found: Vec<_> = votes.into_iter().collect();
    found.sort_by(|a, b| b.1.total_cmp(&a.1));
    found
        .into_iter()
        .map(|(item, vote)| Hit {
            item,
            score: vote as f32,
        })
        .collect()
}

/// Put the relevant entries before the rest of the period and its neighbours.
pub(super) fn merge(relevant: Vec<Hit>, closest: Vec<Hit>, limit: usize) -> Vec<Hit> {
    let seen: std::collections::BTreeSet<_> = relevant.iter().map(|hit| hit.item.clone()).collect();
    relevant
        .into_iter()
        .map(|hit| Hit {
            score: 1.0 + hit.score,
            ..hit
        })
        .chain(closest.into_iter().filter(|hit| !seen.contains(&hit.item)))
        .take(limit)
        .collect()
}

/// A judge reads the words of a passage, not its date, so its order alone
/// loses the period. Keep a share of the places for entries inside it, in the
/// judge's order. The best match stays first, and nothing falls more than
/// [`LIFTED`] places. Without a period this changes nothing.
pub(super) fn keep(hits: &mut [Ranked]) {
    let (mut inside, mut lifted) = (0, 0);
    for at in 0..hits.len() {
        if lifted < LIFTED
            && !hits[at].inside
            && inside < (at + 1) / SHARE
            && let Some(ahead) = hits[at..].iter().position(liftable)
        {
            hits[at..=at + ahead].rotate_right(1);
            lifted += 1;
        }
        inside += usize::from(hits[at].inside);
    }
}

/// A fitting date never lifts a suspected injection, or a statement whose
/// source is missing. A typed judge puts the latter below zero.
fn liftable(hit: &Ranked) -> bool {
    hit.inside
        && hit.advice.is_none_or(|advice| {
            advice.prompt_injection.unwrap_or(0.0) < 0.5 && hit.judged.is_some_and(|s| s >= 0.0)
        })
}
