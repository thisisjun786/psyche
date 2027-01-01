// SPDX-License-Identifier: AGPL-3.0-only
use super::{
    Query, Ranking,
    changes::{Changes, previous},
    cited::{Passage, Support, support as check},
    record, sequence,
};
use crate::mind::{
    claim::{Kind, Moment, Quote, Ref, Standing, Verdict},
    ports::{Item, Kept, Said, View},
};
use psys_outlets::{Owner, commit::Unsure, outlets::SourceRef};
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
    let ids: Vec<_> = versions.iter().map(|k| k.seq).collect();
    let verdicts = if ids.len() > 1 {
        view.verdicts(owner, &ids).await?
    } else {
        vec![]
    };
    let changes = Changes::new(versions.iter(), verdicts.iter().map(|(_, v)| v));
    let mut found = BTreeSet::new();
    let mut pending = vec![seq];
    while let Some(id) = pending.pop() {
        if found.insert(id) {
            pending.extend(changes.incoming(id).iter().map(|e| e.old));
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

#[derive(Default)]
pub(super) struct Evidence {
    pub changes: Changes,
    pub pages: Vec<Kept>,
    pub claims: BTreeMap<u64, Kept>,
    pub lines: BTreeMap<Ref, Said>,
    pub fiction: BTreeSet<Ref>,
    pub roots: BTreeMap<u64, Vec<Ref>>,
    pub ranges: BTreeMap<Ref, Vec<Quote>>,
    pub covered: BTreeSet<u64>,
    pub verdicts: BTreeMap<u64, Verdict>,
    /// Pairs with a verdict of any kind, also when both statements hold.
    pub compared: BTreeSet<(Ref, Ref)>,
    /// Settled predecessors left out of an answer about the present.
    pub stale: BTreeSet<u64>,
    /// Originals cited by those predecessors alone.
    pub dropped: BTreeSet<Ref>,
    /// What the judge is sure has nothing to do with the question. It does not
    /// come back as the context of another match.
    pub unfit: BTreeSet<super::Item>,
    /// Facts that lead to the answer together. The note keeps room for them.
    pub links: super::chain::Links,
    /// Only filled for a judge, before any visible range is cut out of a line.
    support: BTreeMap<u64, Support>,
}

impl Evidence {
    // The best match may introduce an unnamed participant. Other lines
    // by that speaker can resolve references across sessions. Weight this
    // clue by its rarity so a ubiquitous narrator contributes little.
    // The best judged match stays first. Returns the combined relevance.
    pub fn rank_support<'a>(
        &'a self,
        hits: &mut [super::Ranked],
    ) -> impl Fn(&super::Ranked) -> f64 + use<'a> {
        let speaker = |hit: &super::Ranked| match &hit.item {
            Item::Said(id) => self.lines[id].speaker.as_str(),
            Item::Claim(id) => self.claims[id].claim.holder.as_str(),
        };
        let anchor = speaker(&hits[0]);
        let count = hits.iter().filter(|hit| speaker(hit) == anchor).count();
        let weight = if anchor.is_empty() {
            0.0
        } else {
            (hits.len() as f64 / count as f64).ln()
        };
        let clue = move |hit: &super::Ranked| {
            if speaker(hit) == anchor && hit.ranks.contains_key(&super::Path::Links) {
                weight
            } else {
                0.0
            }
        };
        // Typed axes already weigh each passage, so there the clue only
        // breaks ties. It must never lift a suspected injection.
        let score = move |hit: &super::Ranked| {
            let judged = f64::from(hit.judged.unwrap());
            judged + if hit.advice.is_some() { 0.0 } else { clue(hit) }
        };
        hits[1..].sort_by(|a, b| {
            let tie = || clue(b).total_cmp(&clue(a));
            score(b).total_cmp(&score(a)).then_with(tie)
        });
        score
    }

    pub fn text(&self, item: &Item) -> Option<&str> {
        match item {
            Item::Claim(id) if self.covered.contains(id) => None,
            Item::Claim(id) => Some(&self.claims.get(id)?.claim.text),
            Item::Said(id) => Some(&self.lines.get(id)?.text),
        }
    }

    pub fn passage(&self, item: &Item) -> Passage {
        match item {
            Item::Said(id) => {
                let line = &self.lines[id];
                Passage {
                    text: format!("{}: {}", line.speaker, line.text),
                    support: Support::Itself,
                }
            }
            Item::Claim(id) => Passage {
                text: self.claims[id].claim.text.clone(),
                support: self.support.get(id).cloned().unwrap_or(Support::Itself),
            },
        }
    }

    pub fn ranked_sources(&self, ranking: &Ranking) -> Vec<SourceRef> {
        let mut refs = Vec::new();
        for hit in &ranking.hits {
            refs.extend(self.hit_sources(&hit.item));
        }
        refs
    }

    pub fn hit_sources(&self, item: &Item) -> Vec<SourceRef> {
        match item {
            Item::Said(line) => vec![line.into()],
            Item::Claim(id) => {
                let mut refs = vec![(&record(*id)).into()];
                if let Some(row) = self.claims.get(id) {
                    refs.extend(row.claim.rests_on());
                }
                if let Some(roots) = self.roots.get(id) {
                    refs.extend(roots.iter().map(SourceRef::from));
                }
                refs
            }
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
        let mut families = BTreeSet::new();
        let mut inline = BTreeMap::<u64, Vec<u64>>::new();
        let mut derived = BTreeSet::new();
        while !ids.is_empty() {
            let batch: Vec<_> = std::mem::take(&mut ids).into_iter().collect();
            let rows = view
                .recallable_at(q.owner, &batch, q.scope.known_by)
                .await?;
            if rows.is_empty() {
                continue;
            }
            let active: Vec<_> = rows.iter().map(|row| row.seq).collect();
            // A requested edition is the answer. Expanding its entire history
            // would reintroduce another revision and its citations.
            let verdicts = if q.scope.edition.is_none() {
                view.verdicts(q.owner, &active).await?
            } else {
                vec![]
            };
            for (seq, v) in verdicts {
                if !known(v.learned_at) {
                    continue;
                }
                data.compared.insert((v.earlier.clone(), v.later.clone()));
                if v.standing == Standing::Together {
                    continue;
                }
                for id in [&v.earlier, &v.later].into_iter().filter_map(sequence) {
                    if seen.insert(id) {
                        ids.insert(id);
                    }
                }
                data.verdicts.insert(seq, v);
            }
            for mut row in rows {
                if q.scope.edition.is_some() {
                    // Limit this presentation copy to direct citations. The
                    // committed record still depends on every ancestor for
                    // withdrawal, but neither roots nor Note.from should
                    // expose an earlier edition or its original lines.
                    if !row.claim.derived_from.is_empty() {
                        derived.insert(row.seq);
                    }
                    row.claim.derived_from.clear();
                    refs.extend(row.claim.evidence.iter().map(|q| q.line.clone()));
                    data.claims.insert(row.seq, row);
                    continue;
                }
                // Keep timelines out of the direct ranking. Their words come
                // from many different hits and can swamp a short question.
                if row.claim.kind == Kind::Page && row.claim.text.contains('\n') {
                    data.pages.push(row);
                    continue;
                }
                // Inline replacements have no verdict. Discover each family
                // once, then hydrate only direct neighbors at the query cutoff.
                if matches!(row.claim.kind, Kind::Reading | Kind::Page)
                    && row.replaced_by.is_some()
                    && !families.contains(&row.seq)
                {
                    for version in view.versions(q.owner, row.seq).await? {
                        families.insert(version.seq);
                        if known(version.claim.learned_at)
                            && let Some(old) = previous(&version)
                        {
                            inline.entry(old).or_default().push(version.seq);
                        }
                    }
                }
                for id in previous(&row)
                    .into_iter()
                    .chain(inline.remove(&row.seq).into_iter().flatten())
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
            let rows = view
                .recallable_at(q.owner, &frontier, q.scope.known_by)
                .await?;
            frontier = parents(&rows, &mut seen);
            bases.extend(rows.into_iter().map(|row| (row.seq, row)));
        }
        let mut outdated = BTreeSet::new();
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
                    // Current interpretations lose their footing with the
                    // observation they interpreted. Historical queries still
                    // have access to both records and their citations.
                    if row.claim.kind == Kind::Reading
                        && k.replaced_by.is_some()
                        && !matches!(k.claim.kind, Kind::Reading | Kind::Page)
                        && q.scope.within.is_none()
                        && q.scope.known_by.is_none()
                    {
                        outdated.insert(seq);
                        break;
                    }
                    pending.extend(k.claim.derived_from.iter().filter_map(sequence));
                    for quote in &k.claim.evidence {
                        if k.claim.fiction {
                            data.fiction.insert(quote.line.clone());
                        }
                        roots.insert(quote.line.clone());
                    }
                }
            }
            if outdated.contains(&seq) {
                continue;
            }
            refs.extend(roots.iter().cloned());
            data.roots.insert(seq, roots.into_iter().collect());
        }
        data.claims.retain(|seq, _| !outdated.contains(seq));
        data.verdicts.retain(|_, v| {
            [&v.earlier, &v.later]
                .into_iter()
                .all(|r| sequence(r).is_some_and(|n| data.claims.contains_key(&n)))
        });
        data.changes = Changes::new(data.claims.values(), data.verdicts.values());
        let lines = if refs.is_empty() {
            vec![]
        } else {
            let centers = refs.into_iter().collect::<Vec<_>>();
            let around = usize::from(q.scope.edition.is_none());
            view.lines(q.owner, &centers, around).await?
        };
        if q.judge.is_some() {
            // A citation can lie outside the period in question and still stand.
            let current: BTreeMap<_, _> = lines
                .iter()
                .filter(|l| known(l.at))
                .map(|l| (&l.source, l))
                .collect();
            for (&seq, row) in &data.claims {
                if !derived.contains(&seq) {
                    let found = check(&row.claim, |id| current.get(id).copied());
                    data.support.insert(seq, found);
                }
            }
        }
        for line in lines {
            if q.covers(&line) {
                data.lines.insert(line.source.clone(), line);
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
