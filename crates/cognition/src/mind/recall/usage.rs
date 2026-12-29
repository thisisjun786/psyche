// SPDX-License-Identifier: AGPL-3.0-only
use super::{super::decision::DAY_MS, Evidence, Item, Moment, Query, Ranked};
use psyche_outlets::Owner;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

/// Counts for one item in the authenticated query scope. Only confirmed uses
/// and handoffs advance last_used_at. Prompt exposure is never a vote.
#[derive(Clone, Copy, Default, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Usage {
    pub exposures: u64,
    pub confirmed: u64,
    pub handoffs: u64,
    pub last_used_at: Option<Moment>,
}

/// What the host knows about how one owner's memories were used.
#[derive(Debug, Default)]
pub struct Habits {
    pub usage: BTreeMap<Item, Usage>,
    /// Out of the working set. A question still finds these. They are no
    /// longer volunteered when a conversation opens.
    pub archived: BTreeSet<u64>,
}

/// The host's side of usage hygiene. Recall itself writes nothing, and what
/// it delivered is no evidence of use.
pub trait UsageLedger: Send + Sync {
    /// The latest snapshot in memory. This is on the path of an answer.
    fn habits(&self, owner: &Owner) -> Arc<Habits>;
    /// Why each memory of a delivered note was selected, or was not.
    fn ranked(&self, owner: &Owner, now: Moment, ranks: Vec<(u64, RankAudit)>);
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RankReason {
    /// Ordinal of the raw count band (0, 1–2, 3–9, 10+).
    pub bucket: u8,
    pub effective_bucket: u8,
    /// Number of bands lost since the last confirmed use or handoff.
    pub decay: u8,
    pub recency: Moment,
    /// Judge score plus speaker support for the scored prefix, fused path
    /// score otherwise. The best judge score comes first even if
    /// support lifts another hit above it. A typed judge's score stands
    /// alone, so neither support nor usage can outweigh its axes. A question
    /// about a period also keeps a few entries from it near the top, so there
    /// a lower value can come first.
    pub relevance: f64,
}

impl Usage {
    pub fn reason(self, now: Moment, recency: Moment, relevance: f64) -> RankReason {
        let bucket: u8 = match self.confirmed.saturating_add(self.handoffs) {
            0 => 0,
            1..=2 => 1,
            3..=9 => 2,
            _ => 3,
        };
        let effective_bucket = match self.last_used_at {
            Some(at) if at <= now => match now.0.saturating_sub(at.0) {
                age if age >= 180 * DAY_MS => 0,
                age if age >= 30 * DAY_MS => bucket.saturating_sub(1),
                _ => bucket,
            },
            // No evidence of a dated use in this snapshot.
            _ => 0,
        };
        RankReason {
            bucket,
            effective_bucket,
            decay: bucket - effective_bucket,
            recency,
            relevance,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Selection {
    Selected,
    ExcludedByBudget,
    /// An original covered by a statement or protected from a split verdict.
    Suppressed,
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RankAudit {
    pub reason: RankReason,
    pub selection: Selection,
}

impl Evidence {
    /// Only compare candidates within the same scoring pass. A bounded
    /// judge's scores and the remaining fusion scores have different scales.
    pub fn break_ties(
        &self,
        hits: &mut [Ranked],
        query: &Query<'_>,
        relevance: impl Fn(&Ranked) -> f64,
    ) {
        let Some(usage) = query.usage else { return };
        let cutoff = query.scope.known_by.unwrap_or(query.now).min(query.now);
        for hit in hits.iter_mut() {
            let recency = match &hit.item {
                Item::Claim(id) => self.claims[id].claim.learned_at,
                Item::Said(id) => self.lines[id].at,
            };
            let relevance = relevance(hit);
            // A newer aggregate cannot tell us the count at the cutoff.
            // Discard it entirely, including the raw band in the audit.
            let counts = usage
                .get(&hit.item)
                .filter(|u| u.last_used_at.is_some_and(|at| at <= cutoff))
                .copied()
                .unwrap_or_default();
            hit.audit = Some(RankAudit {
                reason: counts.reason(query.now, recency, relevance),
                selection: Selection::ExcludedByBudget,
            });
        }
        for tied in hits.chunk_by_mut(|a, b| {
            a.audit.unwrap().reason.relevance == b.audit.unwrap().reason.relevance
        }) {
            tied.sort_by_key(|hit| {
                let reason = hit.audit.unwrap().reason;
                std::cmp::Reverse((reason.effective_bucket, reason.recency))
            });
        }
    }
}
