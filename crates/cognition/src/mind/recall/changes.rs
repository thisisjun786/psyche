// SPDX-License-Identifier: AGPL-3.0-only
use super::sequence;
use crate::mind::{
    claim::{Kind, Moment, Standing, Verdict, Why},
    ports::Kept,
};
use std::collections::BTreeMap;

#[derive(Clone, Copy)]
pub(super) struct Change {
    pub old: u64,
    pub new: u64,
    pub why: Why,
    pub boundary: Option<Moment>,
}

pub(super) fn previous(row: &Kept) -> Option<u64> {
    if !matches!(row.claim.kind, Kind::Page | Kind::Reading) {
        return None;
    }
    sequence(&row.claim.replaces.as_ref()?.claim)
}

#[derive(Default)]
pub(super) struct Changes {
    outgoing: BTreeMap<u64, Vec<Change>>,
    incoming: BTreeMap<u64, Vec<Change>>,
}

impl Changes {
    /// Both inputs are standing at the caller's cutoff. An edge also needs
    /// both endpoints in this selection, including when following a trace.
    pub fn new<'a>(
        rows: impl Iterator<Item = &'a Kept>,
        verdicts: impl Iterator<Item = &'a Verdict>,
    ) -> Self {
        let rows: BTreeMap<_, _> = rows.map(|k| (k.seq, k)).collect();
        let mut result = Self::default();
        let mut add = |edge: Change| {
            result.outgoing.entry(edge.old).or_default().push(edge);
            result.incoming.entry(edge.new).or_default().push(edge);
        };
        for &row in rows.values() {
            if let Some(old) = previous(row)
                && let Some(before) = rows.get(&old)
                && old != row.seq
                && before.claim.kind == row.claim.kind
                && before.claim.holder == row.claim.holder
                && before.claim.fiction == row.claim.fiction
                && let Some(link) = &row.claim.replaces
            {
                add(Change {
                    old,
                    new: row.seq,
                    why: link.why,
                    boundary: row.claim.held.from,
                });
            }
        }
        for v in verdicts {
            if let Standing::Replaces(why) = v.standing
                && let (Some(old), Some(new)) = (sequence(&v.earlier), sequence(&v.later))
                && let (Some(a), Some(b)) = (rows.get(&old), rows.get(&new))
                && old != new
                && a.claim.fiction == b.claim.fiction
            {
                add(Change {
                    old,
                    new,
                    why,
                    boundary: v.boundary,
                });
            }
        }
        result
    }

    pub fn outgoing(&self, id: u64) -> &[Change] {
        self.outgoing.get(&id).map_or(&[], Vec::as_slice)
    }

    pub fn branches(&self, id: u64) -> bool {
        self.outgoing(id)
            .windows(2)
            .any(|pair| pair[0].new != pair[1].new)
    }

    pub fn incoming(&self, id: u64) -> &[Change] {
        self.incoming.get(&id).map_or(&[], Vec::as_slice)
    }

    /// Return the record supplying the effective boundary along with its instant.
    pub fn end(&self, row: &Kept) -> Option<(Moment, u64)> {
        self.outgoing(row.seq)
            .iter()
            .filter(|e| matches!(e.why, Why::Changed | Why::Ended))
            .filter_map(|e| e.boundary.map(|at| (at, e.new)))
            .chain(row.claim.held.to.map(|at| (at, row.seq)))
            .min_by_key(|&(at, _)| at)
    }
}
