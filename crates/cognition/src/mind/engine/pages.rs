// SPDX-License-Identifier: AGPL-3.0-only
//! Page membership is exact. A ranked search can miss both the previous
//! edition and the observations made before a subject qualified for a page.
use super::{Engine, error, kind, ledger::Ledger, material::evidence, order::Numbers, record};
use crate::mind::{
    claim::{Claim, Kind, Ref},
    ports::Item,
    thought::Material,
};
use psyche_outlets::{Owner, commit::Record, run::WorkerError};
use std::collections::{BTreeSet, HashMap, HashSet};

const WINDOW: usize = 1024;

#[derive(Default)]
pub(super) struct Index {
    through: usize,
    topics: HashMap<(String, bool), Topic>,
}

#[derive(Default)]
struct Topic {
    claims: Vec<u64>,
    page: Option<usize>,
}

fn subjects(c: &Claim) -> impl Iterator<Item = (String, bool)> + '_ {
    c.about
        .iter()
        .chain(c.relation.iter().map(|r| &r.subject))
        .filter(|s| !s.trim().is_empty())
        .map(|s| (s.clone(), c.fiction))
}

impl Index {
    fn extend(
        &mut self,
        rows: &[Record],
        owner: &Owner,
        hidden: &HashSet<u64>,
    ) -> Result<(), WorkerError> {
        for (i, row) in rows.iter().enumerate().skip(self.through) {
            if row.proposal.kind != kind::CLAIM || hidden.contains(&row.seq) {
                continue;
            }
            let c: Claim = serde_json::from_str(&row.proposal.body.0)
                .map_err(|_| error("invalid page source"))?;
            if !c.shared() || (c.kind == Kind::Page && c.holder != owner.agent()) {
                continue;
            }
            for subject in subjects(&c) {
                let topic = self.topics.entry(subject).or_default();
                if c.kind == Kind::Page {
                    topic.page = Some(i);
                } else if topic.claims.last() != Some(&row.seq) {
                    topic.claims.push(row.seq);
                }
            }
        }
        self.through = rows.len();
        Ok(())
    }
}

impl Engine {
    pub(super) async fn page_material(
        &self,
        owner: &Owner,
        ids: &[u64],
        ledger: &mut Ledger,
        numbers: &Numbers,
    ) -> Result<Material, WorkerError> {
        let mut fresh = self.standing_claims(owner, ids).await?;
        let mut m = Material {
            holder: owner.agent().to_owned(),
            fresh: ids.iter().filter_map(|n| fresh.remove(n)).collect(),
            ..Default::default()
        };
        let touched: BTreeSet<_> = m
            .fresh
            .iter()
            .filter(|k| !matches!(k.claim.kind, Kind::Page | Kind::Reading))
            .flat_map(|k| subjects(&k.claim))
            .collect();
        if touched.is_empty() {
            return Ok(m);
        }
        ledger.pages.extend(&ledger.rows, owner, &ledger.hidden)?;
        let mut near = BTreeSet::new();
        let through = ids.iter().map(|n| numbers.id(*n)).max().unwrap_or_default();
        for subject in touched {
            let Some(topic) = ledger.pages.topics.get(&subject) else {
                continue;
            };
            // Do not consume later batches as context. A surviving edition
            // can be ahead of the cursor while replaying after a withdrawal.
            let mut end = through;
            if let Some(i) = topic.page {
                let page = &ledger.rows[i];
                near.insert(page.seq);
                for source in &page.proposal.made_from {
                    let Some(n) = source
                        .id
                        .strip_prefix("record:")
                        .and_then(|id| id.parse().ok())
                    else {
                        continue;
                    };
                    if topic.claims.binary_search(&n).is_ok() {
                        end = end.max(numbers.id(n));
                    }
                }
            }
            let mut observations = topic
                .claims
                .iter()
                .copied()
                .filter(|n| numbers.id(*n) <= end)
                .collect::<Vec<_>>();
            observations.sort_unstable_by_key(|n| numbers.id(*n));
            // Keep the first three observations as context and overlap by a
            // full batch so a turn straddling the boundary still fits next time.
            let start = observations.len().saturating_sub(1) / WINDOW * WINDOW;
            near.extend(observations.iter().take(3));
            near.extend(&observations[start.saturating_sub(super::think::FRESH)..]);
        }
        let near: Vec<_> = near.into_iter().filter(|n| !ids.contains(n)).collect();
        m.near = self
            .standing_claims(owner, &near)
            .await?
            .into_values()
            .collect();
        if m.near.len() != near.len() {
            return Err(error("page sources changed during follow"));
        }
        let all: Vec<_> = ids.iter().chain(&near).copied().collect();
        m.verdicts = self
            .view
            .verdicts(owner, &all)
            .await
            .map_err(|e| error(&e.0))?;
        let lines = evidence(&m);
        m.said = self
            .view
            .lines(owner, &lines, 0)
            .await
            .map_err(|e| error(&e.0))?;
        if m.said.len() != lines.len() {
            return Err(error("missing page evidence"));
        }
        Ok(m)
    }
}

// The window holds one volume per subject, plus overlap and the fresh batch.
// If an edition no longer fits, keep it intact and start a continuation.
// Only the thought's projection changes: freeze and fence the full selection.
pub(super) fn continuations(m: &mut Material) -> Vec<(Item, String)> {
    let known: HashSet<_> = m
        .fresh
        .iter()
        .chain(&m.near)
        .map(|k| k.seq)
        .chain(m.verdicts.iter().map(|(n, _)| *n))
        .map(|id| Ref::from(&record(id)))
        .collect();
    let mut notices = vec![];
    m.near.retain(|k| {
        if k.claim.kind == Kind::Page && k.claim.derived_from.iter().any(|r| !known.contains(r)) {
            notices.push((Item::Claim(k.seq), "page_continued".into()));
            return false;
        }
        true
    });
    notices
}
