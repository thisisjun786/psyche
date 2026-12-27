// SPDX-License-Identifier: MIT
//! `View::apply` ignores equal marks, and an indexed item's vector is immutable.
//! Keep unnumbered lines until the next seat write, and recovered vectors for
//! the life of this index. Never advance either durable cursor for a local change.
use super::{Batch, Engine, Mark, Owner, Ref, Said, Unsure, WorkerError, record, unsure};
use crate::mind::engine::link::Pairs;
use crate::mind::{
    claim::{Moment, Span, Verdict},
    ports::{Difference, Hit, Impact, Inspection, Item, Kept, Scope, View, Walk},
    recall::MemoryView,
};
use psyche_outlets::BoxFuture;
use std::{collections::HashSet, sync::Arc};

#[derive(Default)]
pub(super) struct Supplement {
    pub lines: Vec<(Said, Vec<f32>)>,
    vectors: Batch,
    index: Option<Arc<MemoryView>>,
}

impl Supplement {
    pub async fn update(
        &self,
        owner: &Owner,
        batch: &Batch,
        new_lines: &HashSet<Ref>,
        mark: Mark,
    ) -> Result<Self, WorkerError> {
        let mut vectors = self.vectors.clone();
        let mut lines = if mark == batch.upto {
            self.lines.clone()
        } else {
            vec![]
        };
        let fallen: HashSet<_> = batch.fallen.iter().map(|r| r.id.as_str()).collect();
        lines.retain(|(line, _)| !fallen.contains(line.source.id.as_str()));
        vectors
            .claims
            .retain(|(seq, _, _)| !fallen.contains(record(*seq).id.as_str()));
        vectors
            .said
            .retain(|(l, _)| !fallen.contains(l.source.id.as_str()));
        for row in &batch.said {
            if let Some(old) = lines.iter_mut().find(|(l, _)| l.source == row.0.source) {
                old.1.clone_from(&row.1);
            } else if mark == batch.upto && new_lines.contains(&row.0.source) {
                lines.push(row.clone());
            } else if !new_lines.contains(&row.0.source)
                && !row.1.is_empty()
                && !self.lines.iter().any(|(l, _)| l.source == row.0.source)
            {
                vectors.said.push(row.clone());
            }
        }
        vectors.claims.extend(
            batch
                .claims
                .iter()
                .filter(|(seq, _, v)| *seq <= mark.record && !v.is_empty())
                .cloned(),
        );
        let mut next = Self {
            lines,
            vectors,
            index: None,
        };
        if !next.lines.is_empty()
            || !next.vectors.said.is_empty()
            || !next.vectors.claims.is_empty()
        {
            let view = MemoryView::default();
            let mut local = next.vectors.clone();
            local.said.extend(next.lines.iter().cloned());
            local.upto.record = 1;
            view.apply(owner, &local).await.map_err(unsure)?;
            next.index = Some(Arc::new(view));
        }
        Ok(next)
    }
}

impl Engine {
    pub(in crate::mind::engine) fn read_view(
        &self,
        owner: &Owner,
    ) -> Result<Arc<dyn View>, WorkerError> {
        self.combined(owner, Pairs::default())
    }

    /// Read current claims after `follow`. Use this for recall, not the raw
    /// search index: pending comparisons are not evidence or saved verdicts.
    /// Links have no timestamp for the start of a dispute. At any explicit
    /// cutoff only the underlying view's dated verdicts establish a dispute.
    pub async fn recall_view(&self, owner: &Owner) -> Result<Arc<dyn View>, WorkerError> {
        let mark = self.view.mark(owner).await.map_err(unsure)?;
        self.combined(owner, self.pairs_at(owner, mark).await?)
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
            None if mark.withdrawal == 0 => Pairs::default(),
            None => Pairs::load(self.seat.as_ref(), owner, mark, self.view.as_ref()).await?,
        };
        Ok(pairs)
    }

    pub(in crate::mind::engine) fn combined(
        &self,
        owner: &Owner,
        pairs: Pairs,
    ) -> Result<Arc<dyn View>, WorkerError> {
        let extra = self
            .sync
            .0
            .lock()
            .map_err(|_| WorkerError("follow state".into()))?
            .get(owner)
            .and_then(|p| p.pending.index.clone());
        Ok(if extra.is_some() || !pairs.0.is_empty() {
            Arc::new(Combined {
                base: self.view.clone(),
                extra: extra.unwrap_or_default(),
                pairs,
            })
        } else {
            self.view.clone()
        })
    }
}

struct Combined {
    base: Arc<dyn View>,
    extra: Arc<MemoryView>,
    pairs: Pairs,
}

type Reply<'a, T> = BoxFuture<'a, Result<T, Unsure>>;
fn combine<'a>(
    first: Reply<'a, Vec<Hit>>,
    second: Reply<'a, Vec<Hit>>,
    limit: usize,
) -> Reply<'a, Vec<Hit>> {
    Box::pin(async move {
        let mut hits = first.await?;
        hits.extend(second.await?);
        hits.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.item.cmp(&b.item))
        });
        let mut seen = HashSet::new();
        hits.retain(|h| seen.insert(h.item.clone()));
        hits.truncate(limit);
        Ok(hits)
    })
}

impl View for Combined {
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
        combine(
            self.base.by_words(o, q, s, l),
            self.extra.by_words(o, q, s, l),
            l,
        )
    }
    fn by_meaning<'a>(
        &'a self,
        o: &'a Owner,
        q: &'a [f32],
        s: Scope,
        l: usize,
    ) -> Reply<'a, Vec<Hit>> {
        combine(
            self.base.by_meaning(o, q, s, l),
            self.extra.by_meaning(o, q, s, l),
            l,
        )
    }
    fn by_time<'a>(&'a self, o: &'a Owner, q: Span, s: Scope, l: usize) -> Reply<'a, Vec<Hit>> {
        combine(
            self.base.by_time(o, q, s, l),
            self.extra.by_time(o, q, s, l),
            l,
        )
    }
    fn by_links<'a>(
        &'a self,
        o: &'a Owner,
        q: &'a [Item],
        n: &'a [String],
        s: Scope,
        l: usize,
    ) -> Reply<'a, Vec<Hit>> {
        combine(
            self.base.by_links(o, q, n, s, l),
            self.extra.by_links(o, q, n, s, l),
            l,
        )
    }
    fn lines<'a>(&'a self, o: &'a Owner, q: &'a [Ref], n: usize) -> Reply<'a, Vec<Said>> {
        Box::pin(async move {
            let mut lines = self.base.lines(o, q, n).await?;
            lines.extend(self.extra.lines(o, q, n).await?);
            lines.sort_by(|a, b| {
                (&a.session, a.place, &a.source).cmp(&(&b.session, b.place, &b.source))
            });
            let mut seen = HashSet::new();
            lines.retain(|l| seen.insert(l.source.clone()));
            Ok(lines)
        })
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
    use psyche_outlets::seat_test::block;

    fn claim(kind: Kind, holder: &str, object: &str) -> Claim {
        Claim {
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
            always: false,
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
            extra: Arc::default(),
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
            extra: Arc::default(),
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
