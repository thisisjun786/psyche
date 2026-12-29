// SPDX-License-Identifier: AGPL-3.0-only
use super::{Claim, Index, Moment, Standing, Verdict, record, sequence};
use crate::mind::{claim::Kind, period::Link};
use std::collections::BTreeMap;

#[derive(Clone, Copy)]
pub(super) struct Edge {
    verdict: Option<u64>,
    pub earlier: u64,
    pub later: u64,
    pub standing: Standing,
    pub boundary: Option<Moment>,
}

impl Edge {
    pub(super) fn is_inline(&self) -> bool {
        self.verdict.is_none()
    }

    pub(super) fn peer(&self, id: u64) -> u64 {
        if self.earlier == id {
            self.later
        } else {
            self.earlier
        }
    }
}

impl Index {
    fn connect(&mut self, edge: Edge) {
        self.edges.entry(edge.earlier).or_default().push(edge);
        self.edges.entry(edge.later).or_default().push(edge);
    }

    pub(super) fn add_verdict(&mut self, seq: u64, verdict: &Verdict) {
        let (Some(earlier), Some(later)) = (sequence(&verdict.earlier), sequence(&verdict.later))
        else {
            return;
        };
        if earlier == later
            || self.fallen.contains(&record(seq))
            || self.verdicts.contains_key(&seq)
        {
            return;
        }
        self.verdicts.insert(seq, verdict.clone());
        self.connect(Edge {
            verdict: Some(seq),
            earlier,
            later,
            standing: verdict.standing,
            boundary: verdict.boundary,
        });
    }

    pub(super) fn add_inline(&mut self, later: u64, claim: &Claim) {
        if matches!(claim.kind, Kind::Reading | Kind::Page)
            && let Some(link) = &claim.replaces
            && let Some(earlier) = sequence(&link.claim)
            && earlier != later
        {
            self.connect(Edge {
                verdict: None,
                earlier,
                later,
                standing: Standing::Replaces(link.why),
                boundary: claim.held.from,
            });
        }
    }

    // All consumers check the same live endpoints, including after a withdrawal.
    pub(super) fn standing(&self, id: u64, cutoff: Option<Moment>) -> impl Iterator<Item = Edge> {
        self.edges
            .get(&id)
            .into_iter()
            .flatten()
            .filter_map(move |edge| {
                if let Some(seq) = edge.verdict
                    && self
                        .verdicts
                        .get(&seq)
                        .is_none_or(|v| cutoff.is_some_and(|at| v.learned_at > at))
                {
                    return None;
                }
                let (old, new) = (self.claim(edge.earlier)?, self.claim(edge.later)?);
                if old.fiction != new.fiction
                    || cutoff.is_some_and(|at| old.learned_at > at || new.learned_at > at)
                {
                    return None;
                }
                if edge.is_inline() {
                    return (old.kind == new.kind && old.holder == new.holder).then_some(*edge);
                }
                // A verdict can be replayed before either of its endpoints.
                let link = Link::between(
                    (edge.earlier, old),
                    (edge.later, new),
                    edge.standing,
                    edge.boundary,
                );
                Some(Edge {
                    earlier: link.earlier,
                    later: link.later,
                    standing: link.standing,
                    boundary: link.boundary,
                    ..*edge
                })
            })
    }

    pub(super) fn verdicts(&self, seqs: &[u64]) -> Vec<(u64, Verdict)> {
        let mut selected = BTreeMap::new();
        for &id in seqs {
            for edge in self.standing(id, None) {
                if let Some(seq) = edge.verdict {
                    selected.entry(seq).or_insert_with(|| Verdict {
                        earlier: record(edge.earlier),
                        later: record(edge.later),
                        standing: edge.standing,
                        boundary: edge.boundary,
                        learned_at: self.verdicts[&seq].learned_at,
                    });
                }
            }
        }
        selected.into_iter().collect()
    }
}
