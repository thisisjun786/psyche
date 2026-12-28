// SPDX-License-Identifier: MIT
//! A question about the present gets the present. The earlier version stays
//! in the index and the seat, and a question about the past still shows it.
use super::{
    Evidence, Query, View,
    hints::{Tense, tense},
};
use crate::mind::{
    claim::{Moment, Ref, Why},
    ports::{Item, Kept},
};
use psyche_outlets::commit::Unsure;
use std::collections::{BTreeMap, BTreeSet};

fn said(row: &Kept) -> Moment {
    row.claim.said_at.unwrap_or(row.claim.learned_at)
}

impl Evidence {
    /// Mark settled predecessors and drop originals that only they cite.
    /// An ending names no new state, so what ended stays beside it.
    pub async fn retire(&mut self, view: &dyn View, q: &Query<'_>) -> Result<(), Unsure> {
        if q.scope.known_by.is_some() || q.scope.within.is_some() || q.scope.edition.is_some() {
            return Ok(());
        }
        let asked = tense(q.question, q.now, q.utc_offset_min);
        if asked == Tense::History {
            return Ok(());
        }
        let settled = |row: &Kept| {
            let edges = self.changes.outgoing(row.seq);
            !edges.is_empty()
                && row.undecided.is_empty()
                && !self.changes.branches(row.seq)
                && edges.iter().all(|e| match e.why {
                    Why::Corrected => true,
                    Why::Changed | Why::Reread => asked == Tense::Present,
                    Why::Ended => false,
                })
        };
        let mut stale: BTreeMap<u64, Moment> = self
            .claims
            .values()
            .filter(|row| settled(row))
            .filter_map(|row| {
                let next = self.changes.outgoing(row.seq).first()?.new;
                Some((row.seq, said(self.claims.get(&next)?)))
            })
            .collect();
        // Another account of the same statement falls with it, unless it was
        // made after the change and may describe a return to the old state.
        for row in self.claims.values() {
            if self.changes.outgoing(row.seq).is_empty()
                && row.undecided.is_empty()
                && let Some(&next) = row.repeats.iter().find_map(|peer| stale.get(peer))
                && said(row) < next
            {
                stale.insert(row.seq, next);
            }
        }
        if stale.is_empty() {
            return Ok(());
        }
        self.stale = stale.into_keys().collect();
        let cited = |rows: &mut dyn Iterator<Item = &Kept>| -> BTreeSet<Ref> {
            rows.flat_map(|row| row.claim.evidence.iter().map(|e| e.line.clone()))
                .collect()
        };
        let live = cited(
            &mut self
                .claims
                .values()
                .filter(|row| !self.stale.contains(&row.seq)),
        );
        let mut lines: BTreeSet<_> = cited(
            &mut self
                .claims
                .values()
                .filter(|row| self.stale.contains(&row.seq)),
        );
        lines.retain(|line| !live.contains(line) && self.lines.contains_key(line));
        if lines.is_empty() {
            return Ok(());
        }
        // The same sentence can support a statement that still holds but did
        // not match this question. Its original must stay available.
        let seeds: Vec<_> = lines.iter().cloned().map(Item::Said).collect();
        let related: Vec<_> = view
            .by_links(q.owner, &seeds, &[], q.scope, q.per_path.max(12))
            .await?
            .into_iter()
            .filter_map(|hit| match hit.item {
                Item::Claim(id) if !self.stale.contains(&id) => Some(id),
                _ => None,
            })
            .collect();
        if !related.is_empty() {
            let rows = view.recallable_at(q.owner, &related, None).await?;
            let live = cited(&mut rows.iter().filter(|row| row.replaced_by.is_none()));
            lines.retain(|line| !live.contains(line));
        }
        self.lines.retain(|line, _| !lines.contains(line));
        self.dropped = lines;
        Ok(())
    }

    /// The successor alone answers, marked with the kind of change behind it.
    pub fn standing<'a>(&'a self, claims: &'a [u64]) -> impl Iterator<Item = u64> + 'a {
        claims.iter().copied().filter(|id| !self.stale.contains(id))
    }

    pub fn superseded(&self, item: &Item) -> bool {
        match item {
            Item::Claim(id) => self.stale.contains(id),
            Item::Said(line) => self.dropped.contains(line),
        }
    }
}
