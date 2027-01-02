// SPDX-License-Identifier: AGPL-3.0-only
//! Rebuildable, owner-local view. A read observes one complete batch boundary.
use super::{parallel::compute, record, sequence};
use crate::mind::{
    claim::{Claim, Moment, Ref, Span, Standing, Verdict, Why},
    ports::{
        Batch, Difference, EmbeddingSpace, Hit, Impact, IndexedLine, Inspection, Item,
        JournalDelta, Kept, Mark, Said, Scope, View, Walk,
    },
};
use psys_outlets::{BoxFuture, Owner, commit::Unsure};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::{Arc, RwLock},
};

mod history;
mod ingest;
mod inspection;
mod links;
mod search;
use search::Space;
#[cfg(test)]
mod tests;
mod time;
pub(in crate::mind) use time::Interval;
mod verdicts;

#[cfg(test)]
#[test]
fn withdrawal_drops_private_postings_and_comparisons() {
    use super::tests::run;
    let view = MemoryView::default();
    let owner = Owner::new("p", "reader", "a").unwrap();
    let line = Said {
        of: None,
        utc_offset_min: None,
        source: Ref {
            id: "source".into(),
            revision: 1,
        },
        session: "s".into(),
        place: 1,
        speaker: "A".into(),
        person: false,
        other: false,
        at: Moment(1),
        text: "amberorchid".into(),
    };
    let mut batch = Batch {
        said: vec![(line.clone(), vec![1., 0.])],
        verdicts: vec![(
            3,
            Verdict {
                earlier: record(1),
                later: record(2),
                standing: Standing::Repeats,
                boundary: None,
                learned_at: Moment(1),
            },
        )],
        upto: Mark {
            record: 3,
            withdrawal: 0,
        },
        ..Batch::default()
    };
    run(view.apply(&owner, &batch)).unwrap();
    view.read(&owner, |i| {
        assert!(i.words.contains_key("amberorchid"));
        assert!(i.edges.contains_key(&2));
    })
    .unwrap();
    batch.fallen = vec![line.source, record(1)];
    batch.upto.withdrawal = 1;
    run(view.apply(&owner, &batch)).unwrap();
    view.read(&owner, |i| {
        assert!(i.words.is_empty() && i.slots.is_empty());
        assert!(i.edges.is_empty() && i.verdicts.is_empty());
        assert!(i.docs.iter().all(Option::is_none));
    })
    .unwrap();
}

/// Exact in-memory search over the journal and committed claims.
#[derive(Default)]
pub struct MemoryView {
    owners: Arc<RwLock<HashMap<Owner, Index>>>,
}

#[derive(Default)]
struct Index {
    embedding: Option<(String, usize)>,
    missing: BTreeSet<Item>,
    shadow: Option<(String, usize)>,
    missing_shadow: BTreeSet<Item>,
    mark: Mark,
    slots: HashMap<Item, usize>,
    docs: Vec<Option<Document>>,
    words: HashMap<String, Vec<usize>>,
    edges: HashMap<u64, Vec<verdicts::Edge>>,
    verdicts: HashMap<u64, Verdict>,
    dependents: HashMap<Ref, Vec<u64>>,
    evidence_count: HashMap<u64, usize>,
    // Access follows required parents even if a child arrived first.
    hidden: HashSet<u64>,
    unshared: HashSet<u64>,
    // Comparisons may span holders but never cross private ancestry.
    private: HashSet<u64>,
    fallen: HashSet<Ref>,
    withdrawn_ids: HashSet<String>,
    latest: HashMap<String, u64>,
    stretches: HashMap<Ref, Ref>,
    // A revision can outlive its last line.
    stretch_revisions: HashMap<String, u64>,
    retired: HashSet<Ref>,
}

struct Document {
    item: Item,
    body: Body,
    vector: Vec<f32>,
    norm: f64,
    /// Of the shadow's model, with its norm. It goes when the document goes.
    shadow: Option<(Vec<f32>, f64)>,
}

enum Body {
    Claim(Box<Claim>),
    Line(Said),
}

type Reply<'a, T> = BoxFuture<'a, Result<T, Unsure>>;

impl Index {
    fn withdraw_revisions(&mut self, batch: &Batch) {
        self.withdrawn_ids.extend(
            batch
                .fallen
                .iter()
                .filter(|r| sequence(r).is_none())
                .map(|r| r.id.clone()),
        );
        if self.withdrawn_ids.is_empty() {
            return;
        }
        let mut fallen = Vec::new();
        if !batch.fallen.is_empty() {
            fallen.extend(self.slots.keys().filter_map(|item| match item {
                Item::Said(r) if self.withdrawn_ids.contains(&r.id) => Some(r.clone()),
                _ => None,
            }));
            fallen.extend(
                self.dependents
                    .keys()
                    .filter(|r| self.withdrawn_ids.contains(&r.id))
                    .cloned(),
            );
        }
        fallen.extend(
            batch
                .said
                .iter()
                .map(|(l, _)| &l.source)
                .chain(
                    batch
                        .claims
                        .iter()
                        .flat_map(|(_, c, _)| c.evidence.iter().map(|q| &q.line)),
                )
                .filter(|r| self.withdrawn_ids.contains(&r.id))
                .cloned(),
        );
        if !fallen.is_empty() {
            self.apply(&Batch {
                fallen,
                ..Batch::default()
            });
        }
    }

    // Ingest drops the documents. Remove their postings and rebuild comparison
    // edges from surviving records so neither endpoint retains a dead verdict.
    fn erase_copies(&mut self) {
        self.stretches.retain(|line, _| !self.fallen.contains(line));
        self.words.retain(|_, postings| {
            postings.retain(|&slot| self.docs[slot].is_some());
            !postings.is_empty()
        });
        self.dependents.retain(|_, children| {
            children.retain(|&id| {
                self.slots.contains_key(&Item::Claim(id)) || self.verdicts.contains_key(&id)
            });
            !children.is_empty()
        });
        self.evidence_count
            .retain(|&id, _| self.slots.contains_key(&Item::Claim(id)));
        let mut comparisons = Index::default();
        for (&seq, verdict) in &self.verdicts {
            if self.fallen.contains(&verdict.earlier) || self.fallen.contains(&verdict.later) {
                self.fallen.insert(record(seq));
            } else {
                comparisons.add_verdict(seq, verdict);
            }
        }
        for doc in self.docs.iter().flatten() {
            if let (Item::Claim(seq), Body::Claim(claim)) = (&doc.item, &doc.body)
                && claim
                    .replaces
                    .as_ref()
                    .is_some_and(|r| !self.fallen.contains(&r.claim))
            {
                comparisons.add_inline(*seq, claim);
            }
        }
        self.edges = comparisons.edges;
        self.verdicts = comparisons.verdicts;
    }
}

/// The items after this one, in order.
fn page(items: &BTreeSet<Item>, after: Option<&Item>, limit: usize) -> Vec<Item> {
    use std::ops::Bound::{Excluded, Unbounded};
    let rest = items.range((after.map_or(Unbounded, Excluded), Unbounded));
    rest.take(limit).cloned().collect()
}

fn poisoned<T>(_: std::sync::PoisonError<T>) -> Unsure {
    Unsure("memory view lock poisoned".into())
}

impl MemoryView {
    fn store(
        &self,
        owner: &Owner,
        batch: &Batch,
        journal: Option<&JournalDelta>,
    ) -> Result<bool, Unsure> {
        let mut owners = self.owners.write().map_err(poisoned)?;
        let index = owners.entry(owner.clone()).or_default();
        if !batch.can_apply(index.mark, journal)? {
            return Ok(false);
        }
        if let Some(delta) = journal {
            for (id, revision) in &delta.revisions {
                if index
                    .stretch_revisions
                    .get(id)
                    .is_some_and(|stored| stored > revision)
                {
                    return Err(Unsure("journal behind view".into()));
                }
            }
            let mut retired = Vec::new();
            for (line, stretch) in &index.stretches {
                if delta.superseded(line, stretch)? {
                    retired.push(line.clone());
                }
            }
            if !retired.is_empty() {
                index.retire(&retired);
            }
        }
        let before = index.fallen.len();
        index.withdraw_revisions(batch);
        index.apply(batch);
        index.restrict(owner.agent(), batch);
        if before != index.fallen.len()
            || batch
                .verdicts
                .iter()
                .any(|(_, v)| index.fallen.contains(&v.earlier) || index.fallen.contains(&v.later))
        {
            index.erase_copies();
        }
        index.mark = batch.upto;
        if let Some(delta) = journal {
            index.stretch_revisions.extend(delta.revisions.clone());
            for (line, stretch) in &delta.origins {
                if index.slots.contains_key(&Item::Said(line.clone())) {
                    index.stretches.insert(line.clone(), stretch.clone());
                }
            }
        }
        Ok(true)
    }

    fn inspect<'a, T: Send + 'a>(
        &'a self,
        owner: &'a Owner,
        read: Inspection,
        f: impl FnOnce(&Index) -> Result<T, Unsure> + Send + 'a,
    ) -> Reply<'a, T> {
        Box::pin(async move {
            let owners = self.owners.read().map_err(poisoned)?;
            let empty = Index::default();
            let index = owners.get(owner).unwrap_or(&empty);
            read.check(index.mark)?;
            f(index)
        })
    }
    fn read<T: Default>(&self, owner: &Owner, f: impl FnOnce(&Index) -> T) -> Result<T, Unsure> {
        let owners = self.owners.read().map_err(poisoned)?;
        Ok(owners.get(owner).map(f).unwrap_or_default())
    }

    fn search(
        &self,
        owner: &Owner,
        f: impl FnOnce(&Index) -> Vec<Hit> + Send + 'static,
    ) -> Reply<'static, Vec<Hit>> {
        let view = Self {
            owners: Arc::clone(&self.owners),
        };
        let owner = owner.clone();
        Box::pin(async move { compute(move || view.read(&owner, f)).await? })
    }
}

impl View for MemoryView {
    fn bind_embedding<'a>(
        &'a self,
        owner: &'a Owner,
        name: &'a str,
        dims: usize,
    ) -> Reply<'a, EmbeddingSpace> {
        Box::pin(async move {
            let mut owners = self.owners.write().map_err(poisoned)?;
            let i = owners.entry(owner.clone()).or_default();
            match &i.embedding {
                Some((n, d)) if n == name && *d == dims => Ok(EmbeddingSpace::Compatible),
                None if !name.is_empty() && dims > 0 && i.slots.len() == i.missing.len() => {
                    i.embedding = Some((name.to_owned(), dims));
                    Ok(EmbeddingSpace::Compatible)
                }
                _ => Ok(EmbeddingSpace::RebuildRequired),
            }
        })
    }
    fn missing<'a>(
        &'a self,
        owner: &'a Owner,
        after: Option<&'a Item>,
        limit: usize,
    ) -> Reply<'a, Vec<Item>> {
        Box::pin(async move { self.read(owner, |i| page(&i.missing, after, limit)) })
    }
    fn walk<'a>(
        &'a self,
        o: &'a Owner,
        w: Walk<'a>,
        at: Moment,
        steps: u8,
        r: Inspection,
    ) -> Reply<'a, Vec<(String, u8)>> {
        self.inspect(o, r, move |i| Ok(i.walk(w, at, steps, r)))
    }
    fn differences<'a>(
        &'a self,
        o: &'a Owner,
        s: &'a str,
        r: Inspection,
    ) -> Reply<'a, Vec<Difference>> {
        self.inspect(o, r, move |i| Ok(i.differences(s, r)))
    }
    fn overlaps<'a>(
        &'a self,
        o: &'a Owner,
        p: &'a [&'a str],
        r: Inspection,
    ) -> Reply<'a, Vec<(u64, u64)>> {
        self.inspect(o, r, move |i| Ok(i.overlaps(p, r)))
    }
    fn shared<'a>(
        &'a self,
        o: &'a Owner,
        seeds: &'a [u64],
        r: Inspection,
    ) -> Reply<'a, Vec<(u64, usize)>> {
        self.inspect(o, r, move |i| Ok(i.shared(seeds, r)))
    }
    fn preview<'a>(&'a self, o: &'a Owner, s: &'a Ref, r: Inspection) -> Reply<'a, Impact> {
        self.inspect(o, r, move |i| i.preview(s, r))
    }
    fn mark<'a>(&'a self, owner: &'a Owner) -> Reply<'a, Mark> {
        Box::pin(async move { self.read(owner, |index| index.mark) })
    }

    fn indexed_lines<'a>(&'a self, owner: &'a Owner) -> Reply<'a, Vec<IndexedLine>> {
        Box::pin(async move {
            self.read(owner, |index| {
                index
                    .slots
                    .keys()
                    .filter_map(|item| match item {
                        Item::Said(line) => {
                            let Body::Line(said) = &index.doc(item)?.body else {
                                return None;
                            };
                            Some((
                                line.clone(),
                                said.session.clone(),
                                index.stretches.get(line).cloned(),
                            ))
                        }
                        Item::Claim(_) => None,
                    })
                    .collect()
            })
        })
    }

    fn has_retired<'a>(&'a self, owner: &'a Owner, sources: &'a [Ref]) -> Reply<'a, bool> {
        Box::pin(async move {
            self.read(owner, |index| {
                sources.iter().any(|r| index.fallen.contains(r))
            })
        })
    }

    fn retired_records<'a>(&'a self, owner: &'a Owner) -> Reply<'a, Vec<u64>> {
        Box::pin(async move {
            self.read(owner, |index| {
                index.retired.iter().filter_map(sequence).collect()
            })
        })
    }

    fn retire<'a>(
        &'a self,
        owner: &'a Owner,
        expected: Mark,
        sources: &'a [Ref],
    ) -> Reply<'a, bool> {
        Box::pin(async move {
            let mut owners = self.owners.write().map_err(poisoned)?;
            let index = owners.entry(owner.clone()).or_default();
            if index.mark != expected {
                return Ok(false);
            }
            index.retire(sources);
            Ok(true)
        })
    }

    fn apply<'a>(&'a self, owner: &'a Owner, batch: &'a Batch) -> Reply<'a, ()> {
        Box::pin(async move { self.store(owner, batch, None).map(|_| ()) })
    }

    fn apply_journal<'a>(
        &'a self,
        owner: &'a Owner,
        batch: &'a Batch,
        delta: &'a JournalDelta,
    ) -> Reply<'a, bool> {
        Box::pin(async move { self.store(owner, batch, Some(delta)) })
    }

    fn supplement<'a>(
        &'a self,
        owner: &'a Owner,
        expected: Mark,
        lines: &'a [Said],
        vectors: &'a [(Item, Vec<f32>)],
    ) -> Reply<'a, bool> {
        Box::pin(async move {
            let mut owners = self.owners.write().map_err(poisoned)?;
            if owners.get(owner).map(|i| i.mark).unwrap_or_default() != expected {
                return Ok(false);
            }
            let index = owners.entry(owner.clone()).or_default();
            index.apply(&Batch {
                said: lines
                    .iter()
                    .filter(|l| !index.withdrawn_ids.contains(&l.source.id))
                    .cloned()
                    .map(|line| (line, vec![]))
                    .collect(),
                ..Batch::default()
            });
            for (item, vector) in vectors {
                if let Some(&slot) = index.slots.get(item)
                    && let Some(doc) = &mut index.docs[slot]
                    && doc.vector.is_empty()
                {
                    let norm = search::norm(vector);
                    if norm > 0. && norm.is_finite() {
                        doc.vector.clone_from(vector);
                        doc.norm = norm;
                        index.missing.remove(item);
                    }
                }
            }
            Ok(true)
        })
    }

    fn bind_shadow<'a>(
        &'a self,
        owner: &'a Owner,
        name: &'a str,
        dims: usize,
    ) -> Reply<'a, EmbeddingSpace> {
        Box::pin(async move {
            let mut owners = self.owners.write().map_err(poisoned)?;
            let index = owners.entry(owner.clone()).or_default();
            if name.is_empty() || dims == 0 {
                return Ok(EmbeddingSpace::RebuildRequired);
            }
            let (bound, width) = index.shadow.get_or_insert_with(|| (name.to_owned(), dims));
            Ok(if bound == name && *width == dims {
                EmbeddingSpace::Compatible
            } else {
                EmbeddingSpace::RebuildRequired
            })
        })
    }

    fn missing_shadow<'a>(
        &'a self,
        owner: &'a Owner,
        after: Option<&'a Item>,
        limit: usize,
    ) -> Reply<'a, Vec<Item>> {
        Box::pin(async move { self.read(owner, |i| page(&i.missing_shadow, after, limit)) })
    }

    fn fill_shadow<'a>(
        &'a self,
        owner: &'a Owner,
        expected: Mark,
        vectors: &'a [(Item, Vec<f32>)],
    ) -> Reply<'a, bool> {
        Box::pin(async move {
            let mut owners = self.owners.write().map_err(poisoned)?;
            let index = owners.entry(owner.clone()).or_default();
            if index.mark != expected {
                return Ok(false);
            }
            for (item, vector) in vectors {
                if let Some(&slot) = index.slots.get(item)
                    && let Some(doc) = &mut index.docs[slot]
                    && doc.shadow.is_none()
                {
                    let norm = search::norm(vector);
                    if norm > 0. && norm.is_finite() {
                        doc.shadow = Some((vector.clone(), norm));
                        index.missing_shadow.remove(item);
                    }
                }
            }
            Ok(true)
        })
    }

    fn clear<'a>(&'a self, owner: &'a Owner) -> Reply<'a, ()> {
        Box::pin(async move {
            self.owners.write().map_err(poisoned)?.remove(owner);
            Ok(())
        })
    }

    fn by_meaning<'a>(
        &'a self,
        owner: &'a Owner,
        vector: &'a [f32],
        scope: Scope,
        limit: usize,
    ) -> Reply<'a, Vec<Hit>> {
        let vector = vector.to_vec();
        self.search(owner, move |index| {
            index.meaning(&vector, Space::Main, scope, limit)
        })
    }

    fn by_shadow<'a>(
        &'a self,
        owner: &'a Owner,
        vector: &'a [f32],
        scope: Scope,
        limit: usize,
    ) -> Reply<'a, Vec<Hit>> {
        let vector = vector.to_vec();
        self.search(owner, move |index| {
            index.meaning(&vector, Space::Shadow, scope, limit)
        })
    }

    fn by_words<'a>(
        &'a self,
        owner: &'a Owner,
        query: &'a str,
        scope: Scope,
        limit: usize,
    ) -> Reply<'a, Vec<Hit>> {
        let query = query.to_owned();
        self.search(owner, move |index| index.words(&query, scope, limit))
    }

    fn by_links<'a>(
        &'a self,
        owner: &'a Owner,
        seeds: &'a [Item],
        names: &'a [String],
        scope: Scope,
        limit: usize,
    ) -> Reply<'a, Vec<Hit>> {
        let seeds = seeds.to_vec();
        let names = names.to_vec();
        self.search(owner, move |index| {
            index.links(&seeds, &names, scope, limit)
        })
    }

    fn by_time<'a>(
        &'a self,
        owner: &'a Owner,
        span: Span,
        scope: Scope,
        limit: usize,
    ) -> Reply<'a, Vec<Hit>> {
        self.search(owner, move |index| index.time(span, scope, limit))
    }

    fn claims_at<'a>(
        &'a self,
        owner: &'a Owner,
        seqs: &'a [u64],
        known_by: Option<Moment>,
    ) -> Reply<'a, Vec<Kept>> {
        Box::pin(async move { self.read(owner, |index| index.kept(seqs, known_by)) })
    }

    fn recallable_at<'a>(
        &'a self,
        owner: &'a Owner,
        seqs: &'a [u64],
        known_by: Option<Moment>,
    ) -> Reply<'a, Vec<Kept>> {
        Box::pin(async move {
            self.read(owner, |index| {
                let mut rows = index.kept(seqs, known_by);
                rows.retain(|k| !index.hidden.contains(&k.seq));
                rows
            })
        })
    }

    fn verdicts<'a>(&'a self, owner: &'a Owner, seqs: &'a [u64]) -> Reply<'a, Vec<(u64, Verdict)>> {
        Box::pin(async move { self.read(owner, |index| index.verdicts(seqs)) })
    }

    fn lines<'a>(&'a self, owner: &'a Owner, of: &'a [Ref], around: usize) -> Reply<'a, Vec<Said>> {
        Box::pin(async move { self.read(owner, |index| index.lines(of, around)) })
    }

    fn versions<'a>(&'a self, owner: &'a Owner, seq: u64) -> Reply<'a, Vec<Kept>> {
        Box::pin(async move { self.read(owner, |index| index.versions(seq)) })
    }
}
