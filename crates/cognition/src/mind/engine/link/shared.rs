// SPDX-License-Identifier: AGPL-3.0-only
//! Reconstruct pending comparisons for an already populated shared view.
//! Work follows withdrawals and affected evidence, not the size of the journal.
use super::{Lines, Link, Owner, Pairs, Record, RecordReader, WorkerError, error, kind};
use crate::mind::{
    engine::{NAME, ledger::parts},
    ports::{Inspection, Mark, View},
};
use psyche_outlets::commit::Unsure;
use std::collections::{BTreeMap, BTreeSet};

fn unsure(e: Unsure) -> WorkerError {
    WorkerError(e.0)
}

async fn at(
    seat: &dyn RecordReader,
    owner: &Owner,
    seq: u64,
) -> Result<Option<Record>, WorkerError> {
    let Some(after) = seq.checked_sub(1) else {
        return Ok(None);
    };
    Ok(seat
        .read(NAME, owner, after, 1)
        .await
        .map_err(unsure)?
        .pop()
        .filter(|r| r.seq == seq))
}

impl Pairs {
    pub(in crate::mind) async fn load(
        seat: &dyn RecordReader,
        owner: &Owner,
        mark: Mark,
        view: &dyn View,
    ) -> Result<Self, WorkerError> {
        // Every replacing verdict is immediately followed by its link in
        // the same atomic batch. Inspect only that exact slot. A gap can
        // span arbitrary unrelated records, including another owner's.
        // Journal edits have no withdrawal cursor. Reconstruct comparisons
        // from surviving records when an earlier joint claim was retired.
        let retired: BTreeSet<_> = view
            .retired_records(owner)
            .await
            .map_err(unsure)?
            .into_iter()
            .collect();
        if !retired.is_empty() {
            let mut ledger = super::Ledger::load(seat, owner).await?;
            ledger
                .rows
                .retain(|r| r.seq <= mark.record && !retired.contains(&r.seq));
            return Self::find(&ledger);
        }
        let mut after = 0;
        let mut rows = BTreeMap::new();
        let mut endpoints = BTreeSet::new();
        let mut sources = BTreeSet::new();
        while after < mark.withdrawal {
            let page = seat.fallen_since(after, 256).await.map_err(unsure)?;
            if page.is_empty() {
                return Err(error("missing withdrawal"));
            }
            for (cursor, source) in page {
                if cursor <= after || cursor > mark.withdrawal {
                    return Err(error("withdrawal during comparison lookup"));
                }
                after = cursor;
                let Some(seq) = source
                    .id
                    .strip_prefix("record:")
                    .and_then(|n| n.parse::<u64>().ok())
                else {
                    continue;
                };
                if seq >= mark.record {
                    continue;
                }
                let Some(row) = at(seat, owner, seq + 1).await? else {
                    continue;
                };
                if row.proposal.kind != kind::LINK {
                    continue;
                }
                let link: Link = serde_json::from_str(&row.proposal.body.0)
                    .map_err(|_| error("invalid link"))?;
                rows.insert(row.seq, row);
                endpoints.extend([link.earlier, link.later]);
                if let Some(joint) = link.joint {
                    let report = at(seat, owner, joint.coverage)
                        .await?
                        .ok_or_else(|| error("missing link coverage"))?;
                    let lines: Lines = serde_json::from_str(&report.proposal.body.0)
                        .map_err(|_| error("invalid link coverage"))?;
                    for pos in joint.positions {
                        sources.insert(
                            lines
                                .ids
                                .get(pos)
                                .ok_or_else(|| error("invalid joint position"))?
                                .clone(),
                        );
                    }
                    rows.insert(report.seq, report);
                }
            }
        }
        if sources.is_empty() {
            return Ok(Self::default());
        }
        for source in sources {
            // A small bound lets the index probe by source instead of joining
            // the entire document table. Preview rejects partial answers.
            let preview = |limit| {
                view.preview(
                    owner,
                    &source,
                    Inspection {
                        fiction: false,
                        minimum: mark,
                        known_by: None,
                        limit,
                    },
                )
            };
            let impact = match preview(32).await {
                Err(Unsure(reason)) if reason == "impact exceeds limit" => {
                    preview(usize::MAX).await
                }
                result => result,
            }
            .map_err(unsure)?;
            endpoints.extend(impact.fall.into_iter().filter(|&id| id <= mark.record));
        }
        for id in endpoints {
            if let Some(row) = at(seat, owner, id).await? {
                if let Some(("check", ids)) = parts(&row.key) {
                    for doubt in ids.split(',').filter_map(|s| s.parse().ok()) {
                        if let Some(r) = at(seat, owner, doubt).await? {
                            rows.insert(r.seq, r);
                        }
                    }
                }
                rows.insert(id, row);
            }
        }
        let mut pairs = Self::resolve(&rows.into_values().collect::<Vec<_>>())?;
        if !pairs.0.is_empty() {
            let ids: Vec<_> = pairs.0.iter().map(|&(a, _)| a).collect();
            for (seq, v) in view.verdicts(owner, &ids).await.map_err(unsure)? {
                if seq <= mark.record {
                    let number = |id: &str| id.strip_prefix("record:")?.parse::<u64>().ok();
                    if let (Some(a), Some(b)) = (number(&v.earlier.id), number(&v.later.id)) {
                        pairs.0.remove(&(a, b));
                        pairs.0.remove(&(b, a));
                    }
                }
            }
        }
        Ok(pairs)
    }
}
