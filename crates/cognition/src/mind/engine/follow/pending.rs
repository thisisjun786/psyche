// SPDX-License-Identifier: AGPL-3.0-only
//! Overlay pending comparisons on the durable view.
use super::{Batch, Engine, Mark, Owner, Ref, Said, Unsure, WorkerError, unsure};
use crate::mind::engine::link::Pairs;
use crate::mind::{
    claim::{Moment, Span, Verdict},
    ports::{Difference, Hit, Impact, IndexedLine, Inspection, Item, Kept, Scope, View, Walk},
};
use psys_outlets::{BoxFuture, outlets::SourceRef};
use std::{collections::HashSet, sync::Arc};

impl Engine {
    pub(in crate::mind::engine) fn read_view(
        &self,
        _owner: &Owner,
    ) -> Result<Arc<dyn View>, WorkerError> {
        self.combined(Pairs::default(), HashSet::new())
    }

    /// Read current claims after `follow`. Use this for recall, not the raw
    /// search index: pending comparisons are not evidence or saved verdicts.
    /// Links have no timestamp for the start of a dispute. At any explicit
    /// cutoff only the underlying view's dated verdicts establish a dispute.
    /// It keeps to the workspace of [`Engine::with_workspace`].
    pub async fn recall_view(&self, owner: &Owner) -> Result<Arc<dyn View>, WorkerError> {
        let view = self.owner_view(owner).await?;
        Ok(match &self.workspace {
            Some(scope) => scope.view(view),
            None => view,
        })
    }

    /// Every workspace of this owner, for work that delivers no memory.
    pub(in crate::mind::engine) async fn owner_view(
        &self,
        owner: &Owner,
    ) -> Result<Arc<dyn View>, WorkerError> {
        let mark = self.view.mark(owner).await.map_err(unsure)?;
        self.combined(self.pairs_at(owner, mark).await?, HashSet::new())
    }

    pub(in crate::mind::engine) async fn pairs_at(
        &self,
        owner: &Owner,
        mark: Mark,
    ) -> Result<Pairs, WorkerError> {
        let pairs = self
            .sync
            .0
            .lock()
            .map_err(|_| WorkerError("follow state".into()))?
            .get(owner)
            .filter(|p| p.mark == mark)
            .map(|p| p.pairs.clone());
        let pairs = match pairs {
            Some(pairs) => pairs,
            None => Pairs::load(self.seat.as_ref(), owner, mark, self.view.as_ref()).await?,
        };
        Ok(pairs)
    }

    pub(in crate::mind::engine) fn combined(
        &self,
        pairs: Pairs,
        invalid: HashSet<SourceRef>,
    ) -> Result<Arc<dyn View>, WorkerError> {
        Ok(if !pairs.0.is_empty() || !invalid.is_empty() {
            Arc::new(Combined {
                base: self.view.clone(),
                pairs,
                invalid,
                shadow: false,
            })
        } else {
            self.view.clone()
        })
    }
}

/// The same view for a question vector of the shadow's model.
pub(in crate::mind::engine) fn in_shadow(base: Arc<dyn View>) -> Arc<dyn View> {
    Arc::new(Combined {
        base,
        pairs: Pairs::default(),
        invalid: HashSet::new(),
        shadow: true,
    })
}

struct Combined {
    base: Arc<dyn View>,
    /// Search by meaning in the shadow index instead of the main one.
    shadow: bool,
    pairs: Pairs,
    invalid: HashSet<SourceRef>,
}

type Reply<'a, T> = BoxFuture<'a, Result<T, Unsure>>;

impl View for Combined {
    fn indexed_lines<'a>(&'a self, o: &'a Owner) -> Reply<'a, Vec<IndexedLine>> {
        self.base.indexed_lines(o)
    }
    fn has_retired<'a>(&'a self, o: &'a Owner, sources: &'a [Ref]) -> Reply<'a, bool> {
        self.base.has_retired(o, sources)
    }
    fn retired_records<'a>(&'a self, o: &'a Owner) -> Reply<'a, Vec<u64>> {
        self.base.retired_records(o)
    }
    fn missing<'a>(
        &'a self,
        o: &'a Owner,
        after: Option<&'a Item>,
        limit: usize,
    ) -> Reply<'a, Vec<Item>> {
        self.base.missing(o, after, limit)
    }
    // Inspections read claims, and every numbered claim is already in the base.
    fn walk<'a>(
        &'a self,
        o: &'a Owner,
        w: Walk<'a>,
        at: Moment,
        steps: u8,
        r: Inspection,
    ) -> Reply<'a, Vec<(String, u8)>> {
        self.base.walk(o, w, at, steps, r)
    }
    fn preview<'a>(&'a self, o: &'a Owner, s: &'a Ref, r: Inspection) -> Reply<'a, Impact> {
        self.base.preview(o, s, r)
    }
    fn differences<'a>(
        &'a self,
        o: &'a Owner,
        s: &'a str,
        r: Inspection,
    ) -> Reply<'a, Vec<Difference>> {
        self.base.differences(o, s, r)
    }
    fn overlaps<'a>(
        &'a self,
        o: &'a Owner,
        single: &'a [&'a str],
        r: Inspection,
    ) -> Reply<'a, Vec<(u64, u64)>> {
        self.base.overlaps(o, single, r)
    }
    fn shared<'a>(
        &'a self,
        o: &'a Owner,
        seeds: &'a [u64],
        r: Inspection,
    ) -> Reply<'a, Vec<(u64, usize)>> {
        self.base.shared(o, seeds, r)
    }
    fn mark<'a>(&'a self, o: &'a Owner) -> Reply<'a, Mark> {
        self.base.mark(o)
    }
    fn apply<'a>(&'a self, _: &'a Owner, _: &'a Batch) -> Reply<'a, ()> {
        Box::pin(async { Err(Unsure("read only".into())) })
    }
    fn clear<'a>(&'a self, _: &'a Owner) -> Reply<'a, ()> {
        Box::pin(async { Err(Unsure("read only".into())) })
    }
    fn by_words<'a>(&'a self, o: &'a Owner, q: &'a str, s: Scope, l: usize) -> Reply<'a, Vec<Hit>> {
        self.base.by_words(o, q, s, l)
    }
    fn by_meaning<'a>(
        &'a self,
        o: &'a Owner,
        q: &'a [f32],
        s: Scope,
        l: usize,
    ) -> Reply<'a, Vec<Hit>> {
        if self.shadow {
            self.base.by_shadow(o, q, s, l)
        } else {
            self.base.by_meaning(o, q, s, l)
        }
    }
    fn by_shadow<'a>(
        &'a self,
        o: &'a Owner,
        q: &'a [f32],
        s: Scope,
        l: usize,
    ) -> Reply<'a, Vec<Hit>> {
        self.base.by_shadow(o, q, s, l)
    }
    fn by_time<'a>(&'a self, o: &'a Owner, q: Span, s: Scope, l: usize) -> Reply<'a, Vec<Hit>> {
        self.base.by_time(o, q, s, l)
    }
    fn by_links<'a>(
        &'a self,
        o: &'a Owner,
        q: &'a [Item],
        n: &'a [String],
        s: Scope,
        l: usize,
    ) -> Reply<'a, Vec<Hit>> {
        self.base.by_links(o, q, n, s, l)
    }
    fn lines<'a>(&'a self, o: &'a Owner, q: &'a [Ref], n: usize) -> Reply<'a, Vec<Said>> {
        self.base.lines(o, q, n)
    }
    fn claims_at<'a>(
        &'a self,
        o: &'a Owner,
        q: &'a [u64],
        known_by: Option<Moment>,
    ) -> Reply<'a, Vec<Kept>> {
        if known_by.is_some() {
            return self.base.claims_at(o, q, known_by);
        }
        Box::pin(async move {
            let mut rows = self.base.claims_at(o, q, known_by).await?;
            self.pairs.mark(&mut rows);
            Ok(rows)
        })
    }
    fn recallable_at<'a>(
        &'a self,
        o: &'a Owner,
        q: &'a [u64],
        known_by: Option<Moment>,
    ) -> Reply<'a, Vec<Kept>> {
        Box::pin(async move {
            let mut rows = self.base.recallable_at(o, q, known_by).await?;
            if !self.invalid.is_empty() {
                rows.retain(|row| !self.invalid.contains(&super::super::record(row.seq)));
            }
            if known_by.is_none() {
                self.pairs.mark(&mut rows);
            }
            Ok(rows)
        })
    }
    fn versions<'a>(&'a self, o: &'a Owner, q: u64) -> Reply<'a, Vec<Kept>> {
        Box::pin(async move {
            let mut rows = self.base.versions(o, q).await?;
            self.pairs.mark(&mut rows);
            Ok(rows)
        })
    }
    fn verdicts<'a>(&'a self, o: &'a Owner, q: &'a [u64]) -> Reply<'a, Vec<(u64, Verdict)>> {
        self.base.verdicts(o, q)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mind::claim::{Claim, Kind, Quote, Relation};
    use crate::mind::recall::MemoryView;
    use psys_outlets::seat_test::block;

    fn claim(kind: Kind, holder: &str, object: &str) -> Claim {
        Claim {
            confidence: None,
            other: false,
            visibility: Default::default(),
            layer: Default::default(),
            revision_state: None,
            kind,
            holder: holder.into(),
            origin: None,
            text: format!("The depot is in {object}."),
            relation: Some(Relation {
                subject: "depot".into(),
                predicate: "location".into(),
                object: object.into(),
            }),
            about: vec!["depot".into(), object.into()],
            held: Span {
                from: Some(Moment(0)),
                to: None,
            },
            said_at: Some(Moment(1)),
            utc_offset_min: None,
            held_utc_offset_min: None,
            learned_at: Moment(1),
            fiction: false,
            evidence: vec![Quote {
                line: Ref {
                    id: format!("line-{holder}-{object}"),
                    revision: 1,
                },
                start: 0,
                end: 1,
            }],
            derived_from: vec![],
            replaces: None,
        }
    }

    fn pending_pair() -> (Owner, Combined) {
        let owner = Owner::new("product", "person", "agent").unwrap();
        let base = Arc::new(MemoryView::default());
        let mut later = claim(Kind::Fact, "Ada", "West");
        later.learned_at = Moment(9);
        let batch = Batch {
            claims: vec![
                (1, claim(Kind::Fact, "Ada", "East"), vec![]),
                (2, later, vec![]),
            ],
            upto: Mark {
                record: 2,
                withdrawal: 0,
            },
            ..Batch::default()
        };
        block(base.apply(&owner, &batch)).unwrap();
        let view = Combined {
            base,
            shadow: false,
            invalid: HashSet::new(),
            pairs: Pairs([(1, 2)].into()),
        };
        (owner, view)
    }

    #[test]
    fn pending_pairs_are_current_with_no_cutoff() {
        let (owner, view) = pending_pair();
        let ids = [1, 2];
        let now = block(view.claims_at(&owner, &ids, None)).unwrap();
        assert_eq!(now[0].undecided, [2]);
        assert_eq!(now[1].undecided, [1]);
        assert_eq!(block(view.claims(&owner, &ids)).unwrap(), now);
    }

    #[test]
    fn an_earlier_cutoff_cannot_inherit_a_present_dispute() {
        let (owner, view) = pending_pair();
        let ids = [1, 2];
        let past = block(view.claims_at(&owner, &ids, Some(Moment(5)))).unwrap();
        assert_eq!(past.len(), 1);
        assert!(past[0].undecided.is_empty());
        let both = block(view.claims_at(&owner, &ids, Some(Moment(10)))).unwrap();
        assert_eq!(both.len(), 2);
        assert!(both.iter().all(|r| r.undecided.is_empty()));
    }

    #[test]
    fn waiting_lines_do_not_hide_the_inspections_of_the_base() {
        let owner = Owner::new("product", "person", "agent").unwrap();
        let base = Arc::new(MemoryView::default());
        let batch = Batch {
            claims: vec![
                (1, claim(Kind::Fact, "Ada", "East"), vec![]),
                (2, claim(Kind::Fact, "Ada", "West"), vec![]),
                (3, claim(Kind::Reading, "one", "North"), vec![]),
                (4, claim(Kind::Reading, "two", "South"), vec![]),
            ],
            upto: Mark {
                record: 4,
                withdrawal: 0,
            },
            ..Batch::default()
        };
        block(base.apply(&owner, &batch)).unwrap();
        let view = Combined {
            base,
            shadow: false,
            invalid: HashSet::new(),
            pairs: Pairs::default(),
        };
        let read = Inspection {
            fiction: false,
            minimum: batch.upto,
            known_by: None,
            limit: 20,
        };
        let line = batch.claims[0].1.evidence[0].line.clone();

        let near = block(view.walk(&owner, Walk::Near("depot"), Moment(2), 1, read)).unwrap();
        assert!(near.contains(&("East".into(), 1)), "{near:?}");
        assert_eq!(block(view.preview(&owner, &line, read)).unwrap().fall, [1]);
        assert_eq!(
            block(view.differences(&owner, "depot", read)).unwrap(),
            [("one".into(), "two".into(), "location".into())]
        );
        assert_eq!(
            block(view.overlaps(&owner, &["location"], read)).unwrap(),
            [(1, 2)]
        );
        assert!(
            block(view.shared(&owner, &[1], read))
                .unwrap()
                .contains(&(1, 1))
        );
    }
}
