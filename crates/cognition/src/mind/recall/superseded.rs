// SPDX-License-Identifier: AGPL-3.0-only
//! A question about the present gets the present. The earlier version stays
//! in the index and the seat, and a question about the past still shows it.
use super::{
    Evidence, Query, Ranking, View,
    changes::Change,
    hints::{Tense, tense},
    record, wording,
};
use crate::mind::{
    claim::{Moment, Ref, Why},
    period,
    ports::{Item, Kept},
};
use psyche_outlets::{
    commit::Unsure,
    outlets::{Note, SourceRef},
};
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
        // A change announced for later has not happened yet.
        let begun = |e: &Change| {
            e.boundary
                .or_else(|| self.claims.get(&e.new)?.claim.held.from)
                .is_none_or(|at| at <= q.now)
        };
        let settled = |row: &Kept| {
            let edges = self.changes.outgoing(row.seq);
            !edges.is_empty()
                && row.undecided.is_empty()
                && !self.changes.branches(row.seq)
                && edges.iter().all(|e| match e.why {
                    Why::Corrected => true,
                    Why::Changed | Why::Reread => asked == Tense::Present && begun(e),
                    Why::Ended => false,
                })
        };
        // The change was about one part of a sentence. A question about
        // another part still needs that sentence.
        let subjects = wording::subjects(q.question);
        let detail = |text: &str, next: u64| {
            wording::compound(text)
                && self.claims.get(&next).is_some_and(|row| {
                    let mut later = wording::words(&row.claim.text);
                    for quote in &row.claim.evidence {
                        if let Some(line) = self.lines.get(&quote.line) {
                            later.extend(wording::words(&line.text));
                        }
                    }
                    let had = wording::words(text);
                    subjects
                        .iter()
                        .any(|forms| !forms.is_disjoint(&had) && forms.is_disjoint(&later))
                })
        };
        let mut stale: BTreeMap<u64, u64> = self
            .claims
            .values()
            .filter(|row| settled(row))
            .filter_map(|row| Some((row.seq, self.changes.outgoing(row.seq).first()?.new)))
            .filter(|(seq, next)| {
                self.claims.contains_key(next) && !detail(&self.claims[seq].claim.text, *next)
            })
            .collect();
        // Another account of the same statement falls with it, unless it was
        // made after the change and may describe a return to the old state.
        for row in self.claims.values() {
            if self.changes.outgoing(row.seq).is_empty()
                && row.undecided.is_empty()
                && let Some(&next) = row.repeats.iter().find_map(|peer| stale.get(peer))
                && said(row) < said(&self.claims[&next])
                && !detail(&row.claim.text, next)
            {
                stale.insert(row.seq, next);
            }
        }
        if stale.is_empty() {
            return Ok(());
        }
        // An original can say more than any statement drawn from it.
        let telling: BTreeSet<Ref> = stale
            .iter()
            .flat_map(|(seq, next)| {
                let quotes = self.claims[seq].claim.evidence.iter();
                quotes.map(move |quote| (&quote.line, *next))
            })
            .filter(|(line, next)| {
                self.lines
                    .get(line)
                    .is_some_and(|said| detail(&said.text, *next))
            })
            .map(|(line, _)| line.clone())
            .collect();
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
        lines.retain(|line| {
            !live.contains(line) && !telling.contains(line) && self.lines.contains_key(line)
        });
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

    /// Look only at what the note shows as standing. A question about one
    /// period or edition does not ask which statement holds now.
    pub fn contested(&self, q: &Query<'_>, ranking: &Ranking, note: &Note) -> Option<(u64, u64)> {
        const HEAD: usize = 32;
        if q.scope.known_by.is_some() || q.scope.within.is_some() || q.scope.edition.is_some() {
            return None;
        }
        let shown: BTreeSet<_> = note.from.iter().collect();
        let rows: Vec<_> = ranking
            .hits
            .iter()
            .filter_map(|hit| match hit.item {
                Item::Claim(id) => self.claims.get(&id),
                Item::Said(_) => None,
            })
            .filter(|row| {
                row.replaced_by.is_none()
                    && self.changes.outgoing(row.seq).is_empty()
                    && !self.stale.contains(&row.seq)
                    && shown.contains(&SourceRef::from(&record(row.seq)))
            })
            .take(HEAD)
            .collect();
        period::contested(&rows, &self.compared)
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
