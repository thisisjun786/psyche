// SPDX-License-Identifier: AGPL-3.0-only
//! Seats allocate numbers in completion order. Thoughts use them for chronology.
//! Permute only the slots of independent extractions, never a derived record
//! across its parents. Translate offers back before validating their support.
use super::{
    error, kind,
    ledger::{Ledger, parts},
};
use crate::mind::{
    claim::{Claim, Ref, Verdict},
    ports::Item,
    thought::{Material, Offer},
};
use psyche_outlets::run::WorkerError;
use serde::Deserialize;
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct Numbers(HashMap<u64, u64>);

#[derive(Deserialize)]
struct Coverage {
    ids: Vec<Ref>,
    #[serde(default)]
    positions: Vec<(u64, usize)>,
}

// Keep pre-upgrade batches in their existing order ahead of resumed work.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Position<'a> {
    Batch(&'a str, u64, usize),
    Journal(u64, usize),
}

impl Numbers {
    pub fn from_ledger(ledger: &Ledger, cutoff: u64) -> Result<Self, WorkerError> {
        let records = &ledger.rows[..ledger.rows.partition_point(|r| r.seq <= cutoff)];
        let mut lines = HashMap::new();
        for r in records {
            if r.proposal.kind == kind::LEFT_OUT
                && let Some(("form", subject)) = parts(&r.key)
            {
                let Some((talk, chunk)) = subject.rsplit_once('/') else {
                    continue;
                };
                let coverage: Coverage = serde_json::from_str(&r.proposal.body.0)
                    .map_err(|_| error("invalid form coverage"))?;
                // Partition keys identify work, not chronology. The journal
                // supplies placement even when a later cut resets chunk zero.
                let run = talk.split_once('/').map_or(talk, |(id, _)| id);
                let ordinal = chunk.parse::<u64>().unwrap_or_default();
                for (index, id) in coverage.ids.into_iter().enumerate() {
                    // A later redraw must keep the line's original position.
                    lines.entry(id).or_insert_with(|| {
                        let position = match coverage.positions.get(index) {
                            Some(&(exchange, offset)) => Position::Journal(exchange, offset),
                            None => Position::Batch(talk, ordinal, index),
                        };
                        (run, position)
                    });
                }
            }
        }
        let mut numbers = Self::default();
        let mut group = Vec::new();
        let mut slots = Vec::new();
        for row in records
            .iter()
            .filter(|r| r.proposal.kind == kind::CLAIM)
            .map(Some)
            .chain([None])
        {
            if let Some(r) = row
                && matches!(parts(&r.key), Some(("form" | "check", _)))
            {
                let c: Claim =
                    serde_json::from_str(&r.proposal.body.0).map_err(|_| error("invalid claim"))?;
                let position = c.evidence.first().and_then(|q| lines.get(&q.line)).copied();
                group.push((c.learned_at, position, c.said_at, r.seq));
                slots.push(r.seq);
            } else {
                group.sort_unstable();
                for ((_, _, _, seq), slot) in group.drain(..).zip(slots.drain(..)) {
                    if seq != slot {
                        numbers.0.insert(seq, slot);
                    }
                }
            }
        }
        Ok(numbers)
    }

    pub fn id(&self, id: u64) -> u64 {
        self.0.get(&id).copied().unwrap_or(id)
    }

    fn reference(&self, r: &mut Ref) {
        if let Some(n) =
            r.id.strip_prefix("record:")
                .and_then(|s| s.parse::<u64>().ok())
            && let Some(mapped) = self.0.get(&n)
        {
            r.id = format!("record:{mapped}");
        }
    }

    fn claim(&self, c: &mut Claim) {
        for r in &mut c.derived_from {
            self.reference(r);
        }
        if let Some(old) = &mut c.replaces {
            self.reference(&mut old.claim);
        }
    }

    fn verdict(&self, v: &mut Verdict) {
        self.reference(&mut v.earlier);
        self.reference(&mut v.later);
    }

    pub fn project(&self, m: &mut Material) -> Self {
        for row in m.fresh.iter_mut().chain(&mut m.near) {
            row.seq = self.id(row.seq);
            row.replaced_by = row.replaced_by.map(|n| self.id(n));
            for id in row.undecided.iter_mut().chain(&mut row.repeats) {
                *id = self.id(*id);
            }
            self.claim(&mut row.claim);
        }
        m.fresh.sort_by_key(|r| r.seq);
        for (a, b) in &mut m.alike {
            (*a, *b) = (self.id(*a), self.id(*b));
        }
        for (_, v) in &mut m.verdicts {
            self.verdict(v);
        }
        Self(self.0.iter().map(|(&a, &b)| (b, a)).collect())
    }

    pub fn restore(&self, mut offer: Offer) -> Offer {
        for c in &mut offer.claims {
            self.claim(c);
        }
        for v in &mut offer.verdicts {
            self.verdict(v);
        }
        for (item, _) in &mut offer.left_out {
            if let Item::Claim(n) = item {
                *n = self.id(*n);
            }
        }
        offer
    }
}
