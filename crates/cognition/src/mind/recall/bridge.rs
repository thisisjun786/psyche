// SPDX-License-Identifier: AGPL-3.0-only
//! Follow names and things from the strongest matches to evidence the question cannot
//! name. "Who bought my bicycle?" finds the bicycle's name first, and only
//! that name finds the sale.
use super::{
    Path, Query, Ranked, Ranking, Status, chain, hints, rank::Search, sequel, until, wording,
};
use crate::mind::{
    claim::Ref,
    korean::stem,
    ports::{Hit, Item, View},
};
use psys_outlets::commit::Unsure;
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    time::Instant,
};

/// Hits whose names are followed directly, then those they led to.
const SEEDS: [usize; 2] = [4, 2];
const NAMES: usize = 4;
/// A name in more items than this does not single anything out.
const COMMON: usize = 12;
/// How many pairs of words of one hit are looked up. Each word costs a search, and
/// something pasted into a conversation can have thousands.
const PAIRS: usize = 32;

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
}

/// A word as a key, without its case and Korean particles.
fn fold(word: &str) -> String {
    stem(&word.to_lowercase()).to_owned()
}

/// What one hit says, before the evidence around it is loaded.
pub(super) struct Hydrated {
    pub item: Item,
    pub text: String,
    speaker: String,
    names: Vec<String>,
    /// The original lines this rests on.
    lines: Vec<Ref>,
}

pub(super) async fn hydrate(
    view: &dyn View,
    q: &Query<'_>,
    items: &[Item],
) -> Result<Vec<Hydrated>, Unsure> {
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
    Ok(items
        .iter()
        .filter_map(|item| {
            let mut names = vec![];
            let (text, speaker, lines) = match item {
                Item::Claim(id) => {
                    let c = &claims.iter().find(|row| row.seq == *id)?.claim;
                    names.extend(c.about.iter().cloned());
                    if let Some(r) = &c.relation {
                        names.extend([r.subject.clone(), r.object.clone()]);
                    }
                    let lines = c.evidence.iter().map(|q| q.line.clone()).collect();
                    (&c.text, &c.holder, lines)
                }
                Item::Said(id) => {
                    let line = lines.iter().find(|l| l.source == *id)?;
                    (&line.text, &line.speaker, vec![id.clone()])
                }
            };
            names.extend(hints::cased_names(text));
            Some(Hydrated {
                item: item.clone(),
                text: text.clone(),
                speaker: speaker.to_lowercase(),
                names,
                lines,
            })
        })
        .collect())
}

impl Hydrated {
    /// Names worth following that the question does not contain.
    fn names(&self, known: &HashSet<String>) -> Vec<String> {
        let mut seen = HashSet::new();
        self.names
            .iter()
            .filter(|name| {
                // An ordinary noun is a topic, and its other mentions are not
                // evidence about this one. Scripts without case keep all names.
                let proper =
                    name.contains(char::is_uppercase) || !name.contains(char::is_lowercase);
                let name = name.trim().to_lowercase();
                // A name the question already contains has had its search.
                proper
                    && name.chars().count() > 1
                    && name != self.speaker
                    && !words(&name).all(|w| known.contains(stem(w)))
                    && seen.insert(name)
            })
            .take(NAMES)
            .cloned()
            .collect()
    }
}

/// Neighbouring words, without Korean particles.
fn pairs(text: &str) -> impl Iterator<Item = [String; 2]> {
    let pairs = wording::pairs(text).into_iter();
    pairs.map(|pair| pair.map(|word| fold(&word)))
}

/// The pairs of a hit that are worth a search. In a long text those with a word of the
/// question come first, and then those from its start.
fn telling(text: &str, known: &HashSet<String>) -> BTreeSet<[String; 2]> {
    let mut seen = HashSet::new();
    let mut pairs: Vec<_> = pairs(text)
        .filter(|pair| !pair.iter().all(|word| known.contains(word)))
        .filter(|pair| seen.insert(pair.clone()))
        .collect();
    pairs.sort_by_key(|pair| !pair.iter().any(|word| known.contains(word)));
    pairs.truncate(PAIRS);
    pairs.into_iter().collect()
}

/// Other entries about the same unnamed thing. "The passport is in the green
/// tin" leads to "I moved the green tin", though neither noun is a name.
async fn things(
    view: &dyn View,
    q: &Query<'_>,
    seed: &Hydrated,
    known: &HashSet<String>,
) -> Result<Vec<Item>, Unsure> {
    let pairs = telling(&seed.text, known);
    if pairs.is_empty() {
        return Ok(vec![]);
    }
    let terms: BTreeSet<_> = pairs.iter().flatten().map(String::as_str).collect();
    let terms = terms.into_iter().collect::<Vec<_>>().join(" ");
    let items: Vec<_> = view
        .by_words(q.owner, &terms, q.scope, COMMON)
        .await?
        .into_iter()
        .map(|hit| hit.item)
        .filter(|item| *item != seed.item)
        .collect();
    Ok(hydrate(view, q, &items)
        .await?
        .into_iter()
        // The original of a claim says nothing new about the thing.
        .filter(|other| other.text != seed.text)
        .filter(|other| self::pairs(&other.text).any(|pair| pairs.contains(&pair)))
        .map(|other| other.item)
        .collect())
}

pub(super) async fn follow(
    view: &dyn View,
    q: &Query<'_>,
    ranking: &mut Ranking,
    deadline: Instant,
) -> chain::Links {
    if q.per_path == 0 || q.scope.edition.is_some() || ranking.hits.is_empty() {
        return chain::Links::default();
    }
    let mut known: HashSet<String> = words(q.question).map(fold).collect();
    for name in [q.owner.agent(), q.owner.person()] {
        known.extend(words(name).map(fold));
    }
    let mut votes = BTreeMap::<Item, u32>::new();
    let result = until(deadline, search(view, q, ranking, known, &mut votes)).await;
    let mut status = match result {
        None => Status::Late,
        Some(Err(error)) => Status::Failed(error.0),
        Some(Ok(())) => Status::Complete,
    };
    let mut links = chain::Links::default();
    if status == Status::Complete {
        match until(deadline, chain::walk(view, q)).await {
            None => status = Status::Late,
            Some(Err(error)) => status = Status::Failed(error.0),
            Some(Ok(found)) => links = found,
        }
    }
    if status == Status::Complete && links.steps.is_empty() {
        match until(deadline, sequel::find(view, q)).await {
            None => status = Status::Late,
            Some(Err(error)) => status = Status::Failed(error.0),
            Some(Ok(found)) => links.steps = found,
        }
    }
    // Every link becomes a hit, so the final withdrawal check covers the facts
    // that the walk passed through as well as the one it reached.
    for (rank, link) in (1_u32..).zip(&links.steps) {
        votes
            .entry(link.item.clone())
            .and_modify(|old| *old = rank.min(*old))
            .or_insert(rank);
    }
    if status == Status::Complete && votes.is_empty() {
        return links;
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
            inside: false,
            judged: None,
            advice: None,
            audit: None,
        }));
    ranking.hits.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.item.cmp(&b.item))
    });
    links
}

async fn search(
    view: &dyn View,
    q: &Query<'_>,
    ranking: &Ranking,
    mut known: HashSet<String>,
    votes: &mut BTreeMap<Item, u32>,
) -> Result<(), Unsure> {
    let mut visited = BTreeSet::new();
    let mut told = BTreeSet::new();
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
        let seeds = hydrate(view, q, &items).await?;
        told.extend(seeds.iter().flat_map(|seed| seed.lines.iter().cloned()));
        let mut found = BTreeMap::<Item, u32>::new();
        if width > 0 {
            for seed in &seeds {
                let Some((rank, _)) = frontier.iter().find(|(_, item)| *item == seed.item) else {
                    continue;
                };
                let related = things(view, q, seed, &known).await?;
                let related = related.into_iter().filter(|item| !visited.contains(item));
                for (position, item) in (1_u32..).zip(related) {
                    let rank = rank + position;
                    found
                        .entry(item)
                        .and_modify(|old| *old = rank.min(*old))
                        .or_insert(rank);
                }
            }
        }
        let names: Vec<_> = seeds
            .iter()
            .filter_map(|seed| {
                let (rank, _) = frontier.iter().find(|(_, item)| *item == seed.item)?;
                let names = seed.names(&known);
                Some(names.into_iter().map(move |name| (*rank, name)))
            })
            .collect::<Vec<_>>()
            .into_iter()
            .flatten()
            .filter(|(_, name)| {
                let fresh = words(name).any(|w| !known.contains(&fold(w)));
                known.extend(words(name).map(fold));
                fresh
            })
            .collect();
        let mut searches: Vec<(u32, Search<'_>)> = vec![];
        for (rank, name) in &names {
            searches.push((*rank, view.by_words(q.owner, name, q.scope, COMMON + 1)));
        }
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
        // The original of a seed, or another claim drawn from it alone, says
        // nothing new. Counting it would let a weak match vouch for itself.
        let items: Vec<_> = found.keys().cloned().collect();
        for other in hydrate(view, q, &items).await? {
            if !other.lines.is_empty() && other.lines.iter().all(|line| told.contains(line)) {
                found.remove(&other.item);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_paste_is_searched_by_a_bounded_number_of_words() {
        let known: HashSet<String> = ["passport".to_owned(), "tin".to_owned()].into();
        let pair = |a: &str, b: &str| [a.to_owned(), b.to_owned()];
        let paste: String = (0..2_000).map(|n| format!("word{n} ")).collect();
        let paste = format!("{paste}green tin");
        assert!(paste.len() > 16_384);
        let pairs = telling(&paste, &known);
        assert_eq!(pairs.len(), PAIRS);
        // What stands beside a word of the question is never cut off.
        assert!(pairs.contains(&pair("green", "tin")));
        assert!(pairs.contains(&pair("word0", "word1")));
        // An ordinary message keeps all of its pairs.
        assert_eq!(
            telling("The passport tin is in the blue tea chest.", &known),
            BTreeSet::from([pair("blue", "tea"), pair("tea", "chest")])
        );
    }
}
