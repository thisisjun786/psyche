// SPDX-License-Identifier: MIT
//! Follow names from the strongest matches to evidence the question cannot
//! name. "Who bought my bicycle?" finds the bicycle's name first, and only
//! that name finds the sale.
use super::{Path, Query, Ranked, Ranking, Status, hints, rank::Search, until};
use crate::mind::ports::{Hit, Item, View};
use psyche_outlets::commit::Unsure;
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    time::Instant,
};

/// Hits whose names are followed directly, then those they led to.
const SEEDS: [usize; 2] = [4, 2];
const NAMES: usize = 4;
/// A name in more items than this does not single anything out.
const COMMON: usize = 12;

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
}

struct Seed {
    item: Item,
    names: Vec<String>,
}

async fn hydrate(
    view: &dyn View,
    q: &Query<'_>,
    items: &[Item],
    known: &HashSet<String>,
) -> Result<Vec<Seed>, Unsure> {
    let mut ids = vec![];
    let mut refs = vec![];
    for item in items {
        match item {
            Item::Claim(id) => ids.push(*id),
            Item::Said(line) => refs.push(line.clone()),
        }
    }
    let claims = if ids.is_empty() {
        vec![]
    } else {
        view.recallable_at(q.owner, &ids, q.scope.known_by).await?
    };
    let lines = if refs.is_empty() {
        vec![]
    } else {
        view.lines(q.owner, &refs, 0).await?
    };
    let mut seeds = vec![];
    for item in items {
        let mut names = vec![];
        let (text, speaker) = match item {
            Item::Claim(id) => {
                let Some(row) = claims.iter().find(|row| row.seq == *id) else {
                    continue;
                };
                let c = &row.claim;
                names.extend(c.about.iter().cloned());
                if let Some(r) = &c.relation {
                    names.extend([r.subject.clone(), r.object.clone()]);
                }
                (&c.text, &c.holder)
            }
            Item::Said(id) => {
                let Some(line) = lines.iter().find(|l| l.source == *id) else {
                    continue;
                };
                (&line.text, &line.speaker)
            }
        };
        names.extend(hints::cased_names(text));
        let speaker = speaker.to_lowercase();
        let mut seen = HashSet::new();
        names.retain(|name| {
            // An ordinary noun is a topic, and its other mentions are not
            // evidence about this one. Scripts without case keep all names.
            let proper = name.contains(char::is_uppercase) || !name.contains(char::is_lowercase);
            let name = name.trim().to_lowercase();
            // A name the question already contains has had its search.
            proper
                && name.chars().count() > 1
                && name != speaker
                && !words(&name).all(|w| known.contains(w))
                && seen.insert(name)
        });
        names.truncate(NAMES);
        seeds.push(Seed {
            item: item.clone(),
            names,
        });
    }
    Ok(seeds)
}

pub(super) async fn follow(
    view: &dyn View,
    q: &Query<'_>,
    ranking: &mut Ranking,
    deadline: Instant,
) {
    if q.per_path == 0 || q.scope.edition.is_some() || ranking.hits.is_empty() {
        return;
    }
    let mut known: HashSet<String> = words(q.question).map(str::to_lowercase).collect();
    for name in [q.owner.agent(), q.owner.person()] {
        known.extend(words(name).map(str::to_lowercase));
    }
    let mut votes = BTreeMap::<Item, u32>::new();
    let result = until(deadline, search(view, q, ranking, known, &mut votes)).await;
    let status = match result {
        None => Status::Late,
        Some(Err(error)) => Status::Failed(error.0),
        Some(Ok(())) => Status::Complete,
    };
    if status == Status::Complete && votes.is_empty() {
        return;
    }
    ranking.paths.insert(Path::Names, status);
    for hit in &mut ranking.hits {
        if let Some(rank) = votes.remove(&hit.item) {
            hit.ranks.insert(Path::Names, rank);
            hit.score = hit.ranks.values().copied().map(Ranked::contribution).sum();
        }
    }
    ranking
        .hits
        .extend(votes.into_iter().map(|(item, rank)| Ranked {
            item,
            ranks: BTreeMap::from([(Path::Names, rank)]),
            score: Ranked::contribution(rank),
            judged: None,
            advice: None,
            audit: None,
        }));
    ranking.hits.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.item.cmp(&b.item))
    });
}

async fn search(
    view: &dyn View,
    q: &Query<'_>,
    ranking: &Ranking,
    mut known: HashSet<String>,
    votes: &mut BTreeMap<Item, u32>,
) -> Result<(), Unsure> {
    let mut visited = BTreeSet::new();
    // Standing order is the distance already travelled from the question.
    let mut frontier: Vec<_> = (1_u32..)
        .zip(&ranking.hits)
        .filter(|(_, hit)| {
            hit.ranks.contains_key(&Path::Words) || hit.ranks.contains_key(&Path::Meaning)
        })
        .take(SEEDS[0])
        .map(|(rank, hit)| (rank, hit.item.clone()))
        .collect();
    for width in SEEDS.into_iter().skip(1).chain([0]) {
        let items: Vec<_> = frontier.iter().map(|(_, item)| item.clone()).collect();
        visited.extend(items.iter().cloned());
        let seeds = hydrate(view, q, &items, &known).await?;
        let mut searches: Vec<(u32, Search<'_>)> = vec![];
        let names: Vec<_> = seeds
            .iter()
            .filter_map(|seed| {
                let (rank, _) = frontier.iter().find(|(_, item)| *item == seed.item)?;
                Some(seed.names.iter().map(move |name| (*rank, name)))
            })
            .flatten()
            .filter(|(_, name)| {
                let fresh = words(name).any(|w| !known.contains(&w.to_lowercase()));
                known.extend(words(name).map(str::to_lowercase));
                fresh
            })
            .collect();
        for (rank, name) in &names {
            searches.push((*rank, view.by_words(q.owner, name, q.scope, COMMON + 1)));
        }
        let mut found = BTreeMap::<Item, u32>::new();
        for (rank, pending) in searches {
            let hits: Vec<Hit> = pending.await?;
            if hits.len() > COMMON {
                continue;
            }
            let items: Vec<_> = hits
                .into_iter()
                .map(|hit| hit.item)
                .filter(|item| !visited.contains(item))
                .collect();
            for (position, item) in (1_u32..).zip(items) {
                let rank = rank + position;
                found
                    .entry(item)
                    .and_modify(|old| *old = rank.min(*old))
                    .or_insert(rank);
            }
        }
        frontier = found
            .iter()
            .map(|(item, rank)| (*rank, item.clone()))
            .collect();
        frontier.sort();
        frontier.truncate(width);
        for (item, rank) in found {
            votes
                .entry(item)
                .and_modify(|old| *old = rank.min(*old))
                .or_insert(rank);
        }
        if frontier.is_empty() {
            break;
        }
    }
    Ok(())
}
