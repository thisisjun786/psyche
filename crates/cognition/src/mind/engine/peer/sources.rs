// SPDX-License-Identifier: MIT
use super::{dream::Deduction, *};
use crate::mind::{
    claim::{Claim, Kind},
    engine::ledger::Ledger,
    ports::Kept,
};

pub(super) struct Original {
    pub support: Support,
    pub target: Target,
    pub quote: String,
}

#[derive(Default)]
pub(super) struct Sources {
    pub originals: BTreeMap<u64, Original>,
    pub deductions: BTreeMap<u64, Deduction>,
}

impl Sources {
    pub fn matches(&self, entry: &PeerEntry, support: &Support) -> bool {
        self.deductions.get(&support.deduction).is_some_and(|d| {
            d.target == entry.target
                && d.observation.kind == entry.kind
                && d.observation.topic == entry.topic
                && d.support == *support
        })
    }
}

fn direct(row: &Kept, as_of: Moment) -> bool {
    let c = &row.claim;
    !c.fiction
        && c.origin.is_none()
        && c.derived_from.is_empty()
        && c.evidence.len() == 1
        && matches!(c.kind, Kind::Fact | Kind::Event | Kind::Opinion)
        && c.learned_at <= as_of
        && c.said_at.is_none_or(|t| t <= as_of)
        && c.held.from.is_none_or(|t| t <= as_of)
        && (c.kind == Kind::Event || c.held.to.is_none_or(|t| as_of < t))
        && row.replaced_by.is_none()
        && row.undecided.is_empty()
}

impl Engine {
    /// Rebuild eligibility from live originals even after a snapshot restore.
    /// A current correction or withdrawal wins at every historical cutoff.
    pub(super) async fn peer_sources(
        &self,
        policy: &Dreamer,
        ledger: &Ledger,
        as_of: Moment,
    ) -> Result<Sources, WorkerError> {
        let owner = &policy.owner;
        if owner.agent() == owner.person() {
            return Err(error("ambiguous peer identity"));
        }
        let mut result = Sources::default();
        let mut claims = BTreeMap::new();
        for row in &ledger.rows {
            if row.proposal.kind == kind::CLAIM && !ledger.hidden.contains(&row.seq) {
                let c: Claim = serde_json::from_str(&row.proposal.body.0)
                    .map_err(|_| error("invalid claim"))?;
                if c.rests_on() == row.proposal.made_from
                    && c.evidence
                        .iter()
                        .any(|q| policy.experiences.contains_key(&q.line))
                {
                    claims.insert(row.seq, c);
                }
            }
        }
        if claims.is_empty() {
            return Ok(result);
        }
        let view = self.recall_view(owner).await?;
        let ids: Vec<_> = claims.keys().copied().collect();
        let rows = view
            .recallable_at(owner, &ids, None)
            .await
            .map_err(|e| error(&e.0))?;
        let lines: BTreeMap<_, _> = self
            .talks(owner)
            .await?
            .into_iter()
            .flat_map(|talk| talk.lines)
            .filter(|l| {
                l.at <= as_of
                    && l.person
                    && l.of.is_none()
                    && policy.experiences.contains_key(&l.source)
            })
            .map(|l| (l.source.clone(), l))
            .collect();
        let mut seen = HashSet::new();
        let mut repeats = HashSet::new();
        for row in rows {
            if !direct(&row, as_of)
                || claims.get(&row.seq) != Some(&row.claim)
                || repeats.contains(&row.seq)
            {
                continue;
            }
            let q = &row.claim.evidence[0];
            let Some(line) = lines.get(&q.line) else {
                continue;
            };
            let event = &policy.experiences[&q.line];
            let Some(others) = policy.sessions.get(&line.session) else {
                continue;
            };
            if !others && event.target == Target::Person {
                continue;
            }
            let range = q.start as usize..q.end as usize;
            let Some(quote) = line.text.get(range.clone()) else {
                continue;
            };
            let Some(reason) = line.text.get(event.reason.clone()) else {
                continue;
            };
            if event.reason.start < range.start
                || event.reason.end > range.end
                || !words(reason)
                || !words(quote)
                || !words(&event.id)
                || !seen.insert((event.target.name(owner), &event.id))
            {
                continue;
            }
            repeats.extend(row.repeats);
            result.originals.insert(
                row.seq,
                Original {
                    support: Support {
                        claim: row.seq,
                        deduction: 0,
                        line: q.line.clone(),
                        session: line.session.clone(),
                        reason: reason.into(),
                        experience: event.id.clone(),
                    },
                    target: event.target,
                    quote: quote.into(),
                },
            );
        }
        // A correction repudiates the earlier interpretation, whereas removal
        // merely removes a witness. Do not rebuild a corrected topic from a
        // subset of the same pre-correction experiences.
        let corrections: BTreeMap<_, _> = ledger
            .rows
            .iter()
            .filter(|r| r.proposal.kind == kind::VERDICT && r.key.0.starts_with("correct/"))
            .filter_map(|r| Some((r.proposal.made_from.first()?, r.seq)))
            .collect();
        let mut corrected = BTreeMap::new();
        for row in &ledger.rows {
            if row.proposal.kind != kind::DEDUCTION || moment(row.proposal.at) > as_of {
                continue;
            }
            let mut d = Deduction::decode(owner, &row.proposal)
                .ok_or_else(|| error("invalid deduction"))?;
            if let Some(&through) = corrections.get(&record(d.support.claim)) {
                let key = (d.target, d.observation.kind, d.observation.topic);
                let cutoff = corrected.entry(key).or_insert(0);
                *cutoff = through.max(*cutoff);
                continue;
            }
            if result
                .originals
                .get(&d.support.claim)
                .is_some_and(|o| o.support == d.support && d.target == o.target.name(owner))
            {
                d.support.deduction = row.seq;
                result.deductions.insert(row.seq, d);
            }
        }
        result.deductions.retain(|_, d| {
            let key = (
                d.target.clone(),
                d.observation.kind,
                d.observation.topic.clone(),
            );
            corrected
                .get(&key)
                .is_none_or(|&cutoff| d.support.claim > cutoff)
        });
        Ok(result)
    }
}
