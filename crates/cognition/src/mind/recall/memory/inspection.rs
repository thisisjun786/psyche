// SPDX-License-Identifier: MIT
use super::*;
use crate::mind::claim::{Kind, Relation};
use std::collections::{BTreeMap, BTreeSet, BinaryHeap};

// Pair counts can grow quadratically. Keep only the requested prefix.
fn retain_first<T: Ord>(rows: &mut BinaryHeap<T>, value: T, limit: usize) {
    if rows.len() < limit {
        rows.push(value);
    } else if let Some(mut last) = rows.peek_mut()
        && value < *last
    {
        *last = value;
    }
}

fn entities(c: &Claim) -> impl Iterator<Item = String> + '_ {
    let endpoints = c
        .relation
        .iter()
        .flat_map(|rel| [&rel.subject, &rel.object]);
    let about = if c.relation.is_none() {
        c.about.as_slice()
    } else {
        &[]
    };
    endpoints
        .chain(about)
        .map(|name| links::key(name))
        .filter(|name| !name.is_empty())
}

impl Index {
    pub(super) fn preview(&self, s: &Ref, r: Inspection) -> Result<Impact, Unsure> {
        let mut pending: Vec<_> = self
            .dependents
            .iter()
            .filter(|(source, _)| {
                source.id == s.id && sequence(source).is_none() && !self.fallen.contains(*source)
            })
            .flat_map(|(_, ids)| ids.iter().copied())
            .collect();
        let mut fall = BTreeSet::new();
        while let Some(id) = pending.pop() {
            if !fall.insert(id) {
                continue;
            }
            if fall.len() > r.limit {
                return Err(Unsure("impact exceeds limit".into()));
            }
            pending.extend(self.dependents.get(&record(id)).into_iter().flatten());
        }
        // A cycle alone cannot supply evidence. Start with surviving inputs,
        // then propagate through the affected subgraph to a fixed point.
        let mut redraw = BTreeSet::new();
        for &id in &fall {
            let Some(c) = self.claim(id) else { continue };
            if c.evidence
                .iter()
                .any(|q| q.line.id != s.id && !self.fallen.contains(&q.line))
                || c.derived_from
                    .iter()
                    .filter_map(sequence)
                    .any(|p| !fall.contains(&p) && self.claim(p).is_some())
            {
                pending.push(id);
            }
        }
        while let Some(id) = pending.pop() {
            if redraw.insert(id) {
                pending.extend(self.dependents.get(&record(id)).into_iter().flatten());
            }
        }
        let known = |id: &u64| {
            self.claim(*id)
                .is_some_and(|c| r.known_by.is_none_or(|t| c.learned_at <= t))
        };
        Ok(Impact {
            fall: fall.into_iter().filter(known).collect(),
            redraw: redraw.into_iter().filter(known).collect(),
        })
    }
    fn inspected_claims(
        &self,
        r: Inspection,
        historical: bool,
    ) -> impl Iterator<Item = (u64, &Claim)> {
        self.docs.iter().flatten().filter_map(move |doc| {
            let (Item::Claim(id), Body::Claim(c)) = (&doc.item, &doc.body) else {
                return None;
            };
            if c.visibility == crate::mind::claim::Visibility::Private
                || c.fiction != r.fiction
                || r.known_by.is_some_and(|t| c.learned_at > t)
                || (c.relation.is_some()
                    && c.replaces.as_ref().is_some_and(|x| x.why == Why::Ended))
                || (!historical && self.state(*id, c, r.known_by).successor.is_some())
            {
                return None;
            }
            Some((*id, c.as_ref()))
        })
    }

    fn relations(
        &self,
        r: Inspection,
        historical: bool,
    ) -> impl Iterator<Item = (u64, &Claim, &Relation)> {
        self.inspected_claims(r, historical)
            .filter_map(|(id, c)| Some((id, c, c.relation.as_ref()?)))
    }

    pub(super) fn walk(
        &self,
        w: Walk<'_>,
        at: Moment,
        steps: u8,
        r: Inspection,
    ) -> Vec<(String, u8)> {
        let (start, target, pred) = match w {
            Walk::Near(a) => (a, None, None),
            Walk::Path(a, b) => (a, Some(b), None),
            Walk::Inside(a, p) => (a, None, Some(p)),
        };
        let mut graph = HashMap::<&str, Vec<&str>>::new();
        for (id, c, rel) in self.relations(r, pred.is_some()) {
            if self.unshared.contains(&id)
                || c.kind != Kind::Fact
                || pred.is_some_and(|p| p != rel.predicate)
                || c.held.from.is_some_and(|t| t > at)
                || c.held.to.is_some_and(|t| t <= at)
            {
                continue;
            }
            if pred.is_some()
                && self.standing(id, r.known_by).any(|e| {
                    e.earlier == id
                        && match e.standing {
                            Standing::Replaces(Why::Changed | Why::Ended) => {
                                e.boundary.is_some_and(|t| t <= at)
                            }
                            Standing::Replaces(Why::Corrected | Why::Reread) => true,
                            Standing::Together | Standing::Undecided | Standing::Repeats => false,
                        }
                })
            {
                continue;
            }
            graph.entry(&rel.object).or_default().push(&rel.subject);
            if pred.is_none() {
                graph.entry(&rel.subject).or_default().push(&rel.object);
            }
        }
        let mut seen = BTreeMap::new();
        if pred.is_none() {
            seen.insert(start, 0);
        }
        let mut frontier = vec![start];
        for depth in 1..=steps {
            let mut next = Vec::new();
            for a in frontier {
                for &b in graph.get(a).into_iter().flatten() {
                    if let std::collections::btree_map::Entry::Vacant(entry) = seen.entry(b) {
                        entry.insert(depth);
                        next.push(b);
                    }
                }
            }
            if next.is_empty() || target.is_some_and(|b| seen.contains_key(b)) {
                break;
            }
            frontier = next;
        }
        seen.into_iter()
            .filter(|&(e, d)| target.map_or(d > 0, |b| b == e))
            .take(r.limit)
            .map(|(e, d)| (e.to_owned(), d))
            .collect()
    }

    pub(super) fn differences(&self, s: &str, r: Inspection) -> Vec<Difference> {
        let mut groups = BTreeMap::<&str, BTreeMap<&str, BTreeSet<&str>>>::new();
        for (_, c, rel) in self.relations(r, false) {
            if c.kind == Kind::Reading && rel.subject == s {
                groups
                    .entry(&rel.predicate)
                    .or_default()
                    .entry(&c.holder)
                    .or_default()
                    .insert(&rel.object);
            }
        }
        let mut rows = BinaryHeap::new();
        for (pred, holders) in groups {
            for (&a, va) in &holders {
                for (&b, vb) in &holders {
                    if a < b && (va.len() > 1 || va != vb) {
                        retain_first(&mut rows, (a, b, pred), r.limit);
                    }
                }
            }
        }
        rows.into_sorted_vec()
            .into_iter()
            .map(|(a, b, p)| (a.to_owned(), b.to_owned(), p.to_owned()))
            .collect()
    }

    pub(super) fn overlaps(&self, p: &[&str], r: Inspection) -> Vec<(u64, u64)> {
        let mut groups = HashMap::<_, Vec<(u64, &str, time::Interval)>>::new();
        let mut rows = BinaryHeap::new();
        for (id, c, rel) in self.relations(r, false) {
            if self.unshared.contains(&id)
                || c.kind != Kind::Fact
                || !p.contains(&rel.predicate.as_str())
            {
                continue;
            }
            let Some(span) = time::Interval::span(c.held) else {
                continue;
            };
            let others = groups.entry((&rel.subject, &rel.predicate)).or_default();
            for &(n, obj, other) in others.iter() {
                if obj != rel.object && span.distance(other) == 0 {
                    retain_first(&mut rows, (id.min(n), id.max(n)), r.limit);
                }
            }
            others.push((id, &rel.object, span));
        }
        rows.into_sorted_vec()
    }

    pub(super) fn shared(&self, seeds: &[u64], r: Inspection) -> Vec<(u64, usize)> {
        let seeds: HashSet<_> = seeds.iter().copied().collect();
        let mut by_name = HashMap::<String, HashSet<u64>>::new();
        for (id, claim) in self
            .inspected_claims(r, false)
            .filter(|(n, _)| !self.unshared.contains(n) && seeds.contains(n))
        {
            for name in entities(claim) {
                by_name.entry(name).or_default().insert(id);
            }
        }
        if by_name.is_empty() {
            return vec![];
        }
        let mut matches = HashSet::<u64>::new();
        let mut rows = BinaryHeap::new();
        for (id, claim) in self.inspected_claims(r, false) {
            if self.unshared.contains(&id) {
                continue;
            }
            matches.clear();
            for name in entities(claim) {
                if let Some(ids) = by_name.get(&name) {
                    matches.extend(ids);
                }
            }
            let count = matches.len();
            if count > 0 {
                retain_first(&mut rows, (std::cmp::Reverse(count), id), r.limit);
            }
        }
        rows.into_sorted_vec()
            .into_iter()
            .map(|(std::cmp::Reverse(count), id)| (id, count))
            .collect()
    }
}
