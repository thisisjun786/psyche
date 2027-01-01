// SPDX-License-Identifier: AGPL-3.0-only
use super::{
    Query, hints,
    parallel::{both, until},
    period, wording,
};
use crate::mind::{
    claim::{Kind, Moment},
    ports::{Hit, Item, View},
};
use psys_outlets::{BoxFuture, Owner, commit::Unsure};
use std::{
    collections::{BTreeMap, BTreeSet},
    future::poll_fn,
    task::Poll,
    time::Instant,
};

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Path {
    Meaning,
    Words,
    Links,
    Time,
    /// Names and things met in the strongest matches of the other paths.
    Names,
    /// First to mention a part of the question that better hits left out.
    Cover,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Complete,
    Late,
    Failed(String),
    /// The judge cannot read these texts, so the fused order stands.
    Skipped,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Ranked {
    pub item: Item,
    /// One-based positions, at most one vote per path.
    pub ranks: BTreeMap<Path, u32>,
    pub score: f64,
    /// Whether the search by time found it inside the period asked about.
    pub inside: bool,
    /// The order within the judged window. A typed judge combines its axes here.
    pub judged: Option<f32>,
    pub advice: Option<super::RecallAdvice>,
    /// Present for each eligible hit when the query supplies usage.
    pub audit: Option<super::RankAudit>,
}

impl Ranked {
    /// The contribution of a one-based path rank before reranking.
    pub fn contribution(rank: u32) -> f64 {
        1.0 / (60.0 + f64::from(rank))
    }
}

#[derive(Default, Debug, PartialEq)]
pub struct Ranking {
    /// Attempted paths, omitting successful time searches with no hits.
    pub paths: BTreeMap<Path, Status>,
    pub judge: Option<Status>,
    pub hits: Vec<Ranked>,
}

impl Ranking {
    pub fn late(&self) -> usize {
        self.paths.values().filter(|s| **s == Status::Late).count()
    }

    /// Drop what a judge found irrelevant among the first `judged` hits, and
    /// return how many of those are left. A score at or below `floor` is
    /// irrelevant. A hit that [`expand`] added, and the search did not find, has
    /// to come closer to the best one found than to the floor. Without a floor
    /// it goes only if the judge told nothing apart. A fact on the way to the
    /// answer, and one from the period asked about, can look irrelevant alone
    /// and stays.
    pub(super) fn relevant(
        &mut self,
        judged: usize,
        found: &BTreeSet<Item>,
        floor: Option<f32>,
    ) -> usize {
        let score = |hit: &Ranked| hit.judged.unwrap_or(f32::NEG_INFINITY);
        let top = &self.hits[..judged];
        let best = top.iter().filter(|hit| found.contains(&hit.item));
        let best = best.map(score).fold(f32::NEG_INFINITY, f32::max);
        let flat = top.iter().all(|hit| hit.judged == top[0].judged);
        let rest = self.hits.split_off(judged);
        self.hits.retain(|hit| {
            let needed = hit.inside || hit.ranks.contains_key(&Path::Names);
            let fits = needed || floor.is_none_or(|floor| score(hit) > floor);
            let added = !found.contains(&hit.item);
            let near = floor.map_or(!flat, |floor| score(hit) >= f32::midpoint(best, floor));
            fits && (!added || near)
        });
        let left = self.hits.len();
        // If nothing of the best is relevant, what ranked behind it is not either.
        if left > 0 {
            self.hits.extend(rest);
        }
        left
    }

    pub fn failed(&self) -> usize {
        self.paths
            .values()
            .filter(|s| matches!(s, Status::Failed(_)))
            .count()
    }
}

pub(super) type Search<'a> = BoxFuture<'a, Result<Vec<Hit>, Unsure>>;

// Hydration separates timelines from direct evidence. Let a path look
// up to twice as far so a timeline need not displace a direct hit.
async fn direct(
    view: &dyn View,
    owner: &Owner,
    known_by: Option<Moment>,
    pending: Search<'_>,
    limit: usize,
) -> Result<Vec<Hit>, Unsure> {
    let mut hits = pending.await?;
    if limit == 0 || hits.len() <= limit {
        return Ok(hits);
    }
    let ids = hits
        .iter()
        .filter_map(|hit| match hit.item {
            Item::Claim(id) => Some(id),
            Item::Said(_) => None,
        })
        .collect::<Vec<_>>();
    if ids.is_empty() {
        hits.truncate(limit);
        return Ok(hits);
    }
    let pages = view
        .claims_at(owner, &ids, known_by)
        .await?
        .into_iter()
        .filter(|row| row.claim.kind == Kind::Page && row.claim.text.contains('\n'))
        .map(|row| row.seq)
        .collect::<BTreeSet<_>>();
    let mut direct = hits
        .iter()
        .enumerate()
        .filter(|(_, hit)| !matches!(hit.item, Item::Claim(id) if pages.contains(&id)));
    if let Some((i, _)) = direct.nth(limit - 1) {
        hits.truncate(i + 1);
    }
    Ok(hits)
}

pub(super) async fn search(view: &dyn View, q: &Query<'_>, deadline: Instant) -> Ranking {
    let hint = hints::local_hints(q.question, q.now, q.utc_offset_min);
    let (o, s) = (q.owner, q.scope);
    let limit = if q.per_path == 0 {
        0
    } else {
        q.per_path.saturating_add(q.given.len().saturating_mul(2))
    };
    let n = limit.saturating_mul(2);
    let terms = wording::terms(q.question);
    let mut paths = vec![
        (Path::Words, view.by_words(o, &terms, s, n)),
        (Path::Links, view.by_links(o, q.seeds, &hint.names, s, n)),
    ];
    if !q.vector.is_empty() {
        let near = async move {
            let mut hits = view.by_meaning(o, q.vector, s, n).await?;
            if let Some(floor) = q.floor {
                hits.retain(|hit| hit.score >= floor);
            }
            Ok(hits)
        };
        paths.push((Path::Meaning, Box::pin(near)));
    }
    if let Some(span) = hint.time {
        let closest = view.by_time(o, span, s, n);
        let relevant = period::relevant(view, q, span, n, deadline);
        let search = async {
            let (closest, relevant) = both(closest, relevant).await;
            Ok(period::merge(relevant, closest?, n))
        };
        paths.push((Path::Time, Box::pin(search)));
    }
    let paths = paths
        .into_iter()
        .map(|(path, pending)| {
            (
                path,
                Box::pin(direct(view, o, s.known_by, pending, limit)) as Search<'_>,
            )
        })
        .collect();
    fuse(paths, deadline).await
}

pub(super) async fn expand(
    view: &dyn View,
    q: &Query<'_>,
    ranking: &mut Ranking,
    deadline: Instant,
) {
    // A first-person hit can identify a speaker the question never names.
    // Use spare link slots for that speaker's other evidence. Only the
    // reranker gets to promote these indirect matches over direct hits.
    let used = ranking
        .hits
        .iter()
        .filter(|h| h.ranks.contains_key(&Path::Links))
        .count();
    if used >= q.per_path || ranking.paths.get(&Path::Links) != Some(&Status::Complete) {
        return;
    }
    let Some(seed) = ranking
        .hits
        .iter()
        .find(|h| matches!(h.item, Item::Said(_)))
    else {
        return;
    };
    let search = view.by_links(
        q.owner,
        std::slice::from_ref(&seed.item),
        &[],
        q.scope,
        q.per_path - used,
    );
    let Some(Ok(related)) = until(deadline, search).await else {
        return;
    };
    let mut seen: std::collections::BTreeSet<_> =
        ranking.hits.iter().map(|h| h.item.clone()).collect();
    for (position, hit) in related.into_iter().enumerate() {
        if seen.insert(hit.item.clone()) {
            let rank = (used + position + 1) as u32;
            ranking.hits.push(Ranked {
                item: hit.item,
                ranks: BTreeMap::from([(Path::Links, rank)]),
                score: Ranked::contribution(rank),
                inside: false,
                judged: None,
                advice: None,
                audit: None,
            });
        }
    }
}

async fn fuse(mut paths: Vec<(Path, Search<'_>)>, deadline: Instant) -> Ranking {
    let mut votes = BTreeMap::<Item, BTreeMap<Path, u32>>::new();
    let mut inside = BTreeSet::<Item>::new();
    let mut ranking = Ranking::default();
    // Completed paths write directly into votes, so dropping the unfinished
    // futures at the shared deadline cannot discard a successful sibling.
    until(
        deadline,
        poll_fn(|cx| {
            paths.retain_mut(|(path, future)| {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    future.as_mut().poll(cx)
                }));
                let status = match result {
                    Ok(Poll::Pending) => return true,
                    // Matches in hand count even if they came a moment late.
                    Err(_) | Ok(Poll::Ready(Err(_))) if crate::mind::now() >= deadline => {
                        Status::Late
                    }
                    Err(_) => Status::Failed("path panicked".into()),
                    Ok(Poll::Ready(Err(error))) => Status::Failed(error.0),
                    Ok(Poll::Ready(Ok(hits))) => {
                        if *path == Path::Time && hits.is_empty() {
                            return false;
                        }
                        let mut place = 0;
                        for group in hits.chunk_by(|a, b| a.score == b.score) {
                            let end = place + group.len() as u32;
                            for (next, hit) in (place + 1..).zip(group) {
                                if *path == Path::Time && period::holds(hit) {
                                    inside.insert(hit.item.clone());
                                }
                                // Storage order must not decide between equals.
                                // Entries inside the asked period all fit it,
                                // so those that only have the date in common
                                // with the question count as one large tie
                                // behind the relevant ones.
                                // Links reach everything about a well connected
                                // name at once, and being one of sixty singles
                                // nothing out.
                                let rank = match path {
                                    Path::Time if place > 0 && period::holds(hit) => end,
                                    Path::Time => place + 1,
                                    Path::Links => end,
                                    _ => next,
                                };
                                votes
                                    .entry(hit.item.clone())
                                    .or_default()
                                    .entry(*path)
                                    .or_insert(rank);
                            }
                            place = end;
                        }
                        Status::Complete
                    }
                };
                ranking.paths.insert(*path, status);
                false
            });
            if paths.is_empty() {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        }),
    )
    .await;
    for (path, _) in paths {
        ranking.paths.insert(path, Status::Late);
    }
    // Sum in path order, break ties in Item order, independent of wake order.
    ranking.hits = votes
        .into_iter()
        .map(|(item, ranks)| Ranked {
            inside: inside.contains(&item),
            item,
            score: ranks.values().copied().map(Ranked::contribution).sum(),
            ranks,
            judged: None,
            advice: None,
            audit: None,
        })
        .collect();
    ranking.hits.sort_by(|a, b| b.score.total_cmp(&a.score));
    ranking
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mind::recall::tests::run;
    use std::{
        future::{pending, ready},
        time::Duration,
    };

    #[test]
    fn empty_time_results_leave_the_other_paths_intact() {
        let hit = Hit {
            item: Item::Claim(1),
            score: 1.0,
        };
        let paths: Vec<(Path, Search<'_>)> = vec![
            (Path::Words, Box::pin(ready(Ok(vec![hit])))),
            (Path::Links, Box::pin(ready(Ok(vec![])))),
            (Path::Time, Box::pin(ready(Ok(vec![])))),
        ];
        let r = run(fuse(paths, Instant::now() + Duration::from_secs(1)));
        assert_eq!(
            r.paths,
            BTreeMap::from([
                (Path::Words, Status::Complete),
                (Path::Links, Status::Complete),
            ])
        );
        assert_eq!(r.hits[0].item, Item::Claim(1));
        assert_eq!(r.hits[0].ranks, BTreeMap::from([(Path::Words, 1)]));
    }

    #[test]
    fn a_name_linked_to_everything_ranks_its_entries_last() {
        let hits = [(1, 2.0), (2, 1.0), (3, 1.0), (4, 1.0)]
            .map(|(id, score)| Hit {
                item: Item::Claim(id),
                score,
            })
            .to_vec();
        let paths: Vec<(Path, Search<'_>)> = vec![(Path::Links, Box::pin(ready(Ok(hits))))];
        let r = run(fuse(paths, Instant::now() + Duration::from_secs(1)));
        let ranks: Vec<_> = r.hits.iter().map(|h| h.ranks[&Path::Links]).collect();
        assert_eq!(ranks, [1, 4, 4, 4]);
    }

    #[test]
    fn a_failed_time_search_is_still_reported() {
        let failed = ready(Err(Unsure("offline".into())));
        let r = run(fuse(
            vec![(Path::Time, Box::pin(failed))],
            Instant::now() + Duration::from_secs(1),
        ));
        assert_eq!(r.paths[&Path::Time], Status::Failed("offline".into()));
    }

    #[test]
    fn failed_and_stalled_paths_preserve_sibling_ranks() {
        let hit = |id| Hit {
            item: Item::Claim(id),
            score: 1.0 / id as f32,
        };
        let paths: Vec<(Path, Search<'_>)> = vec![
            (Path::Time, Box::pin(pending())),
            (Path::Words, Box::pin(ready(Err(Unsure("offline".into()))))),
            (Path::Links, Box::pin(ready(Ok(vec![hit(1), hit(2)])))),
            (Path::Meaning, Box::pin(ready(Ok(vec![hit(2), hit(2)])))),
        ];
        let r = run(fuse(paths, Instant::now() + Duration::from_millis(50)));
        assert_eq!((r.failed(), r.late()), (1, 1));
        assert_eq!(r.paths[&Path::Time], Status::Late);
        assert_eq!(r.hits[0].item, Item::Claim(2));
        assert_eq!(r.hits[0].ranks[&Path::Links], 2);
        assert!((r.hits[0].score - (1.0 / 61.0 + 1.0 / 62.0)).abs() < 1e-12);
    }
}
