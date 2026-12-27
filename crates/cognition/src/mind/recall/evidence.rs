// SPDX-License-Identifier: MIT
use super::{Query, Ranking, record, sequence};
use crate::mind::{
    claim::{Kind, Moment, Quote, Ref, Standing, Verdict, Why},
    ports::{Item, Kept, Said, View},
};
use psyche_outlets::{Owner, commit::Unsure, outlets::SourceRef};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Default, PartialEq)]
pub struct Trace {
    /// Only the requested claim and its predecessors, oldest first.
    pub versions: Vec<Kept>,
    pub bases: Vec<Kept>,
    pub lines: Vec<Said>,
}

/// Follow record references, including indirect evidence, without assuming
/// consecutive sequence numbers. For inspection of the current view only.
pub async fn trace(view: &dyn View, owner: &Owner, seq: u64) -> Result<Trace, Unsure> {
    let mut versions = view.versions(owner, seq).await?;
    // `replaced_by` names one successor, but a claim can have several.
    // Walk the edges themselves to find every predecessor.
    let ids: Vec<_> = versions.iter().map(|k| k.seq).collect();
    let mut earlier = BTreeMap::<u64, Vec<u64>>::new();
    for row in &versions {
        earlier.entry(row.seq).or_default().extend(previous(row));
    }
    if ids.len() > 1 {
        for (_, v) in view.verdicts(owner, &ids).await? {
            if matches!(v.standing, Standing::Replaces(_))
                && let (Some(old), Some(new)) = (sequence(&v.earlier), sequence(&v.later))
            {
                earlier.entry(new).or_default().push(old);
            }
        }
    }
    let mut found = BTreeSet::new();
    let mut pending = vec![seq];
    while let Some(id) = pending.pop() {
        if found.insert(id) {
            pending.extend(earlier.remove(&id).unwrap_or_default());
        }
    }
    versions.retain(|row| found.contains(&row.seq));
    let result = Trace {
        versions,
        ..Trace::default()
    };
    support(view, owner, result, None).await
}

pub(super) async fn page_support(
    view: &dyn View,
    owner: &Owner,
    row: &Kept,
    cutoff: Option<Moment>,
) -> Result<Trace, Unsure> {
    if cutoff.is_none() {
        return trace(view, owner, row.seq).await;
    }
    // Only the selected version's own citations can support its excerpt.
    support(
        view,
        owner,
        Trace {
            versions: vec![row.clone()],
            ..Trace::default()
        },
        cutoff,
    )
    .await
}

async fn support(
    view: &dyn View,
    owner: &Owner,
    mut result: Trace,
    cutoff: Option<Moment>,
) -> Result<Trace, Unsure> {
    let mut seen = result.versions.iter().map(|row| row.seq).collect();
    let mut frontier = parents(&result.versions, &mut seen);
    while !frontier.is_empty() {
        let rows = view.claims_at(owner, &frontier, cutoff).await?;
        frontier = parents(&rows, &mut seen);
        result.bases.extend(rows);
    }
    let refs: Vec<_> = result
        .versions
        .iter()
        .chain(&result.bases)
        .flat_map(|row| row.claim.evidence.iter().map(|q| q.line.clone()))
        .collect();
    if !refs.is_empty() {
        result.lines = view.lines(owner, &refs, 1).await?;
        if let Some(at) = cutoff {
            result.lines.retain(|l| l.at <= at);
        }
    }
    Ok(result)
}

fn parents(rows: &[Kept], seen: &mut BTreeSet<u64>) -> Vec<u64> {
    rows.iter()
        .flat_map(|k| &k.claim.derived_from)
        .filter_map(sequence)
        .filter(|id| seen.insert(*id))
        .collect()
}

pub(super) fn previous(row: &Kept) -> Option<u64> {
    if !matches!(row.claim.kind, Kind::Page | Kind::Reading) {
        return None;
    }
    sequence(&row.claim.replaces.as_ref()?.claim)
}

#[derive(Default)]
pub(super) struct Evidence {
    pub pages: Vec<Kept>,
    pub claims: BTreeMap<u64, Kept>,
    pub lines: BTreeMap<Ref, Said>,
    pub fiction: BTreeSet<Ref>,
    pub roots: BTreeMap<u64, Vec<Ref>>,
    pub ranges: BTreeMap<Ref, Vec<Quote>>,
    pub covered: BTreeSet<u64>,
    pub verdicts: BTreeMap<u64, Verdict>,
}

impl Evidence {
    // The best match may introduce an unnamed participant. Other lines
    // by that speaker can resolve references across sessions. Weight this
    // clue by its rarity so a ubiquitous narrator contributes little.
    pub fn rank_support(&self, hits: &mut [super::Ranked]) {
        let speaker = |hit: &super::Ranked| match &hit.item {
            Item::Said(id) => self.lines[id].speaker.as_str(),
            Item::Claim(id) => self.claims[id].claim.holder.as_str(),
        };
        let anchor = speaker(&hits[0]);
        if anchor.is_empty() {
            return;
        }
        let count = hits.iter().filter(|hit| speaker(hit) == anchor).count();
        let weight = (hits.len() as f64 / count as f64).ln();
        let score = |hit: &super::Ranked| {
            let support = if speaker(hit) == anchor && hit.ranks.contains_key(&super::Path::Links) {
                weight
            } else {
                0.0
            };
            f64::from(hit.judged.unwrap()) + support
        };
        hits[1..].sort_by(|a, b| score(b).total_cmp(&score(a)));
    }

    pub fn outgoing(&self, row: &Kept) -> Option<(Why, Option<Moment>)> {
        let next = self.claims.get(&row.replaced_by?)?;
        if let Some(edge) = &next.claim.replaces
            && previous(next) == Some(row.seq)
        {
            return Some((edge.why, next.claim.held.from));
        }
        self.verdicts.values().find_map(|v| match v.standing {
            Standing::Replaces(why)
                if sequence(&v.earlier) == Some(row.seq)
                    && sequence(&v.later) == Some(next.seq) =>
            {
                Some((why, v.boundary))
            }
            _ => None,
        })
    }

    /// The earliest known end. A replacement can bring it forward, never extend it.
    pub fn end(&self, row: &Kept) -> Option<Moment> {
        let inline = match self.outgoing(row) {
            Some((Why::Changed | Why::Ended, boundary)) => boundary,
            _ => None,
        };
        self.verdicts
            .values()
            .filter(|v| {
                matches!(v.standing, Standing::Replaces(Why::Changed | Why::Ended))
                    && sequence(&v.earlier) == Some(row.seq)
            })
            .filter_map(|v| v.boundary)
            .chain(inline)
            .chain(row.claim.held.to)
            .min()
    }

    pub fn incoming(&self, row: &Kept) -> Option<Why> {
        previous(row)
            .and_then(|id| self.claims.get(&id))
            .filter(|old| old.replaced_by == Some(row.seq))
            .and_then(|_| row.claim.replaces.as_ref().map(|r| r.why))
            .or_else(|| {
                self.verdicts.values().find_map(|v| match v.standing {
                    Standing::Replaces(why) if sequence(&v.later) == Some(row.seq) => Some(why),
                    _ => None,
                })
            })
    }
    pub fn text(&self, item: &Item) -> Option<&str> {
        match item {
            Item::Claim(id) if self.covered.contains(id) => None,
            Item::Claim(id) => Some(&self.claims.get(id)?.claim.text),
            Item::Said(id) => Some(&self.lines.get(id)?.text),
        }
    }

    pub fn sources(&self) -> Vec<SourceRef> {
        self.lines
            .keys()
            .map(SourceRef::from)
            .chain(self.claims.keys().map(|&id| SourceRef::from(&record(id))))
            .chain(self.claims.values().flat_map(|k| k.claim.rests_on()))
            .collect()
    }

    pub async fn load(view: &dyn View, q: &Query<'_>, ranking: &Ranking) -> Result<Self, Unsure> {
        let mut data = Self::default();
        let mut ids = BTreeSet::new();
        let mut refs = BTreeSet::new();
        for hit in &ranking.hits {
            match &hit.item {
                Item::Claim(seq) => {
                    ids.insert(*seq);
                }
                Item::Said(line) => {
                    refs.insert(line.clone());
                }
            }
        }
        let known = |time: Moment| q.scope.known_by.is_none_or(|cut| time <= cut);
        let mut seen = ids.clone();
        while !ids.is_empty() {
            let batch: Vec<_> = std::mem::take(&mut ids).into_iter().collect();
            let rows = view.claims_at(q.owner, &batch, q.scope.known_by).await?;
            if rows.is_empty() {
                continue;
            }
            let active: Vec<_> = rows.iter().map(|row| row.seq).collect();
            let verdicts = view.verdicts(q.owner, &active).await?;
            for (seq, v) in verdicts {
                if !known(v.learned_at) || v.standing == Standing::Together {
                    continue;
                }
                for id in [&v.earlier, &v.later].into_iter().filter_map(sequence) {
                    if seen.insert(id) {
                        ids.insert(id);
                    }
                }
                data.verdicts.insert(seq, v);
            }
            for row in rows {
                // Keep timelines out of the direct ranking. Their words come
                // from many different hits and can swamp a short question.
                if row.claim.kind == Kind::Page && row.claim.text.contains('\n') {
                    data.pages.push(row);
                    continue;
                }
                for id in previous(&row)
                    .into_iter()
                    .chain(row.replaced_by)
                    .chain(row.repeats.iter().copied())
                    .chain(row.undecided.iter().copied())
                {
                    if seen.insert(id) {
                        ids.insert(id);
                    }
                }
                for quote in &row.claim.evidence {
                    refs.insert(quote.line.clone());
                    if row.claim.fiction {
                        data.fiction.insert(quote.line.clone());
                    }
                }
                data.claims.insert(row.seq, row);
            }
        }
        data.verdicts.retain(|_, v| {
            [&v.earlier, &v.later]
                .into_iter()
                .all(|r| sequence(r).is_some_and(|n| data.claims.contains_key(&n)))
        });
        // Follow bases for their original lines without promoting unrelated
        // derived claims into the ranked set.
        let mut frontier: Vec<_> = data
            .claims
            .values()
            .flat_map(|k| &k.claim.derived_from)
            .filter_map(sequence)
            .filter(|id| seen.insert(*id))
            .collect();
        let mut bases = BTreeMap::new();
        while !frontier.is_empty() {
            let rows = view.claims_at(q.owner, &frontier, q.scope.known_by).await?;
            frontier = parents(&rows, &mut seen);
            bases.extend(rows.into_iter().map(|row| (row.seq, row)));
        }
        for (&seq, row) in &data.claims {
            if row.claim.derived_from.is_empty() {
                continue;
            }
            let mut pending: Vec<_> = row.claim.derived_from.iter().filter_map(sequence).collect();
            let mut visited = BTreeSet::from([seq]);
            let mut roots = BTreeSet::new();
            while let Some(id) = pending.pop() {
                if !visited.insert(id) {
                    continue;
                }
                if let Some(k) = data.claims.get(&id).or_else(|| bases.get(&id)) {
                    pending.extend(k.claim.derived_from.iter().filter_map(sequence));
                    for quote in &k.claim.evidence {
                        if k.claim.fiction {
                            data.fiction.insert(quote.line.clone());
                        }
                        roots.insert(quote.line.clone());
                    }
                }
            }
            refs.extend(roots.iter().cloned());
            data.roots.insert(seq, roots.into_iter().collect());
        }
        if !refs.is_empty() {
            let centers = refs.into_iter().collect::<Vec<_>>();
            for line in view.lines(q.owner, &centers, 1).await? {
                if known(line.at)
                    && q.scope.within.is_none_or(|s| {
                        s.from.is_none_or(|t| t <= line.at) && s.to.is_none_or(|t| line.at < t)
                    })
                {
                    data.lines.insert(line.source.clone(), line);
                }
            }
        }
        if !data.roots.is_empty() && data.lines.values().any(|l| l.of.is_some()) {
            // Resolve only cited bases. Neighbors are context, never witnesses.
            // The resolver reads references without promoting ancestor text to hits.
            let origins = super::origins::Origins::follow(
                view,
                q.owner,
                &data.lines,
                data.roots.values().flatten(),
                |line| known(line.at),
            )
            .await?;
            for roots in data.roots.values_mut() {
                *roots = origins.distinct(roots.iter());
            }
        }
        Ok(data)
    }
}
