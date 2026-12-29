// SPDX-License-Identifier: AGPL-3.0-only
//! A link survives both endpoints. It routes a question, never a verdict.
use super::{error, kind, ledger::Ledger};
use crate::mind::claim::{Ref, Standing, Verdict, Why};
use crate::mind::ports::Kept;
use psyche_outlets::{
    At, Json, Owner,
    commit::{Proposal, Record, RecordReader},
    run::WorkerError,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeSet, HashMap, HashSet};

mod compare;
mod shared;

pub(super) fn joint_link(row: &Record) -> Result<bool, WorkerError> {
    if row.proposal.kind != kind::LINK {
        return Ok(false);
    }
    let link: Link =
        serde_json::from_str(&row.proposal.body.0).map_err(|_| error("invalid link"))?;
    Ok(link.joint.is_some())
}

#[derive(Clone, Serialize, Deserialize)]
struct Joint {
    coverage: u64,
    positions: Vec<usize>,
}

#[derive(Default, Clone)]
pub(in crate::mind) struct Pairs(pub(super) BTreeSet<(u64, u64)>);

impl Pairs {
    pub(in crate::mind) fn mark(&self, rows: &mut [Kept]) {
        for row in rows {
            for &(a, b) in &self.0 {
                let peer = if row.seq == a {
                    b
                } else if row.seq == b {
                    a
                } else {
                    continue;
                };
                if !row.undecided.contains(&peer) {
                    row.undecided.push(peer);
                }
            }
        }
    }

    pub(super) fn find(ledger: &Ledger) -> Result<Self, WorkerError> {
        if !ledger.has_joint_link {
            return Ok(Self::default());
        }
        let mut pairs = Self::resolve(&ledger.rows)?;
        pairs
            .0
            .retain(|(a, b)| !ledger.hidden.contains(a) && !ledger.hidden.contains(b));
        Ok(pairs)
    }

    fn resolve(rows: &[Record]) -> Result<Self, WorkerError> {
        let mut pairs = Self::default();
        let mut links = HashMap::<u64, Vec<u64>>::new();
        let mut joints = Vec::new();
        let mut settled = HashSet::new();
        let mut draws = HashMap::<u64, Vec<&Record>>::new();
        let mut doubts = HashMap::new();
        for row in rows {
            match row.proposal.kind.as_str() {
                kind::LINK => {
                    let link: Link = serde_json::from_str(&row.proposal.body.0)
                        .map_err(|_| error("invalid link"))?;
                    links.entry(link.earlier).or_default().push(link.later);
                    if let Some(joint) = link.joint {
                        joints.push((link.earlier, joint));
                    }
                }
                kind::VERDICT => {
                    if let [a, b] = row.proposal.made_from.as_slice() {
                        settled.insert((a, b));
                        settled.insert((b, a));
                    }
                }
                kind::CLAIM | kind::DOUBT => {
                    let coverage = match super::ledger::parts(&row.key) {
                        Some(("form", s)) => s
                            .split_once("/again/")
                            .and_then(|(_, tail)| tail.split('/').next()?.parse::<u64>().ok()),
                        Some(("check", s)) => s
                            .split(',')
                            .find_map(|id| doubts.get(&id.parse::<u64>().ok()?).copied()),
                        _ => None,
                    };
                    if let Some(id) = coverage {
                        if row.proposal.kind == kind::DOUBT {
                            doubts.insert(row.seq, id);
                        } else {
                            draws.entry(id).or_default().push(row);
                        }
                    }
                }
                _ => {}
            }
        }
        let get = |seq| {
            rows.binary_search_by_key(&seq, |r| r.seq)
                .ok()
                .map(|i| &rows[i])
        };
        for (old, joint) in joints {
            if get(old).is_some() {
                continue;
            }
            let Some(draws) = draws.get(&joint.coverage) else {
                continue;
            };
            let Some(report) = get(joint.coverage) else {
                continue;
            };
            let lines: Lines = serde_json::from_str(&report.proposal.body.0)
                .map_err(|_| error("invalid link coverage"))?;
            let mut stack = vec![old];
            let mut seen = HashSet::new();
            while let Some(id) = stack.pop() {
                if !seen.insert(id) {
                    continue;
                }
                for &later in links.get(&id).into_iter().flatten() {
                    if get(later).is_none() {
                        stack.push(later);
                        continue;
                    }
                    for r in draws {
                        if r.seq != later
                            && !settled.contains(&(&super::record(r.seq), &super::record(later)))
                            && joint
                                .positions
                                .iter()
                                .filter_map(|&p| lines.ids.get(p))
                                .any(|line| r.proposal.made_from.contains(&line.into()))
                        {
                            pairs.0.insert((r.seq, later));
                        }
                    }
                }
            }
        }
        Ok(pairs)
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Link {
    earlier: u64,
    later: u64,
    reason: Why,
    #[serde(skip_serializing_if = "Option::is_none")]
    joint: Option<Joint>,
}

#[derive(Deserialize)]
struct Lines {
    ids: Vec<Ref>,
}

#[derive(Default)]
pub(in crate::mind) struct Positions(HashMap<u64, Joint>);

impl Positions {
    // Resolve the exact batch while its claim is still readable. The coverage
    // row survives, but neither a batch offset nor a gap identifies a claim.
    fn locate(&mut self, rows: &[Record], seq: u64) -> Result<(), WorkerError> {
        let i = rows.partition_point(|r| r.seq < seq);
        let Some(old) = rows.get(i).filter(|r| r.seq == seq) else {
            return Ok(());
        };
        let basis = &old.proposal.made_from;
        if basis.len() < 2 || !old.key.0.starts_with("form/") {
            return Ok(());
        }
        let Some(row) = rows[i + 1..]
            .iter()
            .take_while(|r| r.key == old.key)
            .find(|r| r.proposal.kind == kind::LEFT_OUT)
        else {
            return Ok(());
        };
        let lines: Lines = serde_json::from_str(&row.proposal.body.0)
            .map_err(|_| error("invalid joint coverage"))?;
        let positions = lines
            .ids
            .iter()
            .enumerate()
            .filter_map(|(n, id)| basis.contains(&id.into()).then_some(n))
            .collect();
        self.0.insert(
            seq,
            Joint {
                coverage: row.seq,
                positions,
            },
        );
        Ok(())
    }

    pub(super) fn for_turn(
        ledger: &Ledger,
        ids: impl Iterator<Item = u64>,
    ) -> Result<Self, WorkerError> {
        let mut positions = Self::default();
        for id in ids {
            positions.locate(&ledger.rows, id)?;
        }
        Ok(positions)
    }

    pub(in crate::mind) async fn for_edit(
        seat: &dyn RecordReader,
        owner: &Owner,
        seq: u64,
    ) -> Result<Self, WorkerError> {
        let rows = seat
            .read(super::NAME, owner, seq.saturating_sub(1), 1)
            .await
            .map_err(|_| error("original unavailable"))?;
        if rows
            .first()
            .is_some_and(|r| r.seq == seq && r.proposal.made_from.len() > 1)
        {
            return Self::for_turn(&Ledger::load(seat, owner).await?, std::iter::once(seq));
        }
        Ok(Self::default())
    }

    pub(in crate::mind) fn link(&self, verdict: &Verdict) -> Option<Proposal> {
        let Standing::Replaces(reason) = verdict.standing else {
            return None;
        };
        let number = |r: &Ref| r.id.strip_prefix("record:")?.parse::<u64>().ok();
        let earlier = number(&verdict.earlier)?;
        let link = Link {
            earlier,
            later: number(&verdict.later)?,
            reason,
            joint: self.0.get(&earlier).cloned(),
        };
        Some(Proposal {
            kind: kind::LINK.into(),
            at: At(0),
            made_from: vec![],
            body: Json(json!(link).to_string()),
        })
    }
}
