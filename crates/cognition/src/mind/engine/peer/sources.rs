// SPDX-License-Identifier: AGPL-3.0-only
use super::{dream::Deduction, *};
use crate::mind::{
    claim::{Claim, Kind, Layer, Standing, Verdict},
    engine::ledger::Ledger,
    ports::Kept,
    recall::sequence,
};

pub(super) struct Original {
    pub support: Support,
    pub key: String,
    pub target: Target,
    pub at: Moment,
    pub quote: String,
    pub witnessed: Option<String>,
}

#[derive(Default)]
pub(super) struct Sources {
    pub originals: BTreeMap<u64, Original>,
    pub deductions: BTreeMap<u64, Deduction>,
}

impl Sources {
    /// A successful empty induction supersedes an earlier pattern while
    /// the entire reassessment still stands. A failed call never does.
    pub fn rejected_pattern(&self, p: &Proposal) -> Option<&Deduction> {
        let result: dream::NoPattern = serde_json::from_str(&p.body.0).ok()?;
        let mut active = result.deductions.iter().map(|id| self.deductions.get(id));
        let first = active.next()??;
        active.all(|d| d.is_some()).then_some(first)
    }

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
                // A card is read in every workspace, so only what the person
                // told about themselves may shape one.
                let shared = self.workspace.is_none() || c.layer == Layer::Personal;
                if shared
                    && c.rests_on() == row.proposal.made_from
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
        let view = self.owner_view(owner).await?;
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
        // Only the endpoints of a chain may be authorized experiences.
        // Read the full graph of standing repeat verdicts by record number
        // without exposing the intervening claims to either model request.
        let mut links = BTreeMap::<u64, Vec<u64>>::new();
        let mut corrections = BTreeMap::new();
        for row in ledger
            .rows
            .iter()
            .filter(|r| r.proposal.kind == kind::VERDICT)
        {
            let verdict: Verdict = serde_json::from_str(&row.proposal.body.0)
                .map_err(|_| error("invalid peer verdict"))?;
            let (Some(a), Some(b)) = (sequence(&verdict.earlier), sequence(&verdict.later)) else {
                continue;
            };
            if verdict.standing == Standing::Repeats {
                links.entry(a).or_default().push(b);
                links.entry(b).or_default().push(a);
            } else if row.key.0.starts_with("correct/") {
                corrections.insert(a, (row.seq, b));
            }
        }
        for (cutoff, line, start, end) in ledger.replacements() {
            for (&id, claim) in &claims {
                if claim.evidence.iter().any(|q| {
                    q.line.id == line && (q.start as usize) < end && start < q.end as usize
                }) {
                    corrections.insert(id, (cutoff, 0));
                }
            }
        }
        let refs: Vec<_> = policy.world.values().map(|w| record(w.seq)).collect();
        let fallen = self.seat.fallen(&refs).await.map_err(|e| error(&e.0))?;
        let mut events = BTreeMap::new();
        let mut witnessed = BTreeMap::new();
        for row in &rows {
            // A synthesis citing several events cannot identify them as one.
            if let [q] = row.claim.evidence.as_slice()
                && let Some(event) = policy.experiences.get(&q.line)
                && let Some(peer) = events.insert(event.id, row.seq)
            {
                links.entry(row.seq).or_default().push(peer);
                links.entry(peer).or_default().push(row.seq);
            }
            if let [q] = row.claim.evidence.as_slice()
                && let Some(world) = policy.world.get(&q.line)
                && let Some(peer) = witnessed.insert(world.seq, row.seq)
            {
                links.entry(row.seq).or_default().push(peer);
                links.entry(peer).or_default().push(row.seq);
            }
        }
        let mut repeats = HashSet::new();
        for row in rows {
            if corrections.contains_key(&row.seq)
                || !direct(&row, as_of)
                || claims.get(&row.seq) != Some(&row.claim)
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
            let Some(quote) = line.passage(q) else {
                continue;
            };
            let Some(reason) = line.text.get(event.reason.clone()) else {
                continue;
            };
            if event.reason.start < range.start
                || event.reason.end > range.end
                || !words(reason)
                || !words(quote)
                || repeats.contains(&(event.target.name(owner), row.seq))
            {
                continue;
            }
            let witness = policy.world.get(&q.line);
            if witness.is_some_and(|w| {
                moment(w.at) > line.at || !words(&w.what) || fallen.contains(&record(w.seq))
            }) {
                continue;
            }
            let mut stack = vec![row.seq];
            while let Some(id) = stack.pop() {
                if repeats.insert((event.target.name(owner), id))
                    && let Some(peers) = links.get(&id)
                {
                    stack.extend(peers);
                }
            }
            let direction = match event.target {
                Target::Observer => "self",
                Target::Person => "person",
            };
            let mut key = format!(
                "deduce/1/{direction}/{}/{}/{}/{}",
                row.seq, event.id, event.reason.start, event.reason.end
            );
            if let Some(w) = witness {
                key.push_str(&format!("/world/{}", w.seq));
            }
            result.originals.insert(
                row.seq,
                Original {
                    support: Support {
                        claim: row.seq,
                        deduction: 0,
                        line: q.line.clone(),
                        session: line.session.clone(),
                        reason: reason.into(),
                        experience: event.id,
                        world_record: witness.map(|w| w.seq),
                    },
                    key,
                    target: event.target,
                    at: line.at,
                    quote: quote.into(),
                    witnessed: witness.map(|w| w.what.clone()),
                },
            );
        }
        // A correction repudiates the earlier interpretation, whereas removal
        // merely removes a witness. Do not rebuild a corrected topic from a
        // subset of the same pre-correction experiences.
        let mut corrected = BTreeMap::new();
        for row in &ledger.rows {
            if row.proposal.kind != kind::DEDUCTION || moment(row.proposal.at) > as_of {
                continue;
            }
            let mut d = Deduction::decode(owner, &row.proposal)
                .ok_or_else(|| error("invalid deduction"))?;
            if let Some(&through) = corrections.get(&d.support.claim) {
                let key = (d.target, d.observation.kind, d.observation.topic);
                let cutoff = corrected.entry(key).or_insert(through);
                *cutoff = through.max(*cutoff);
                continue;
            }
            if result.originals.get(&d.support.claim).is_some_and(|o| {
                o.support == d.support
                    && d.target == o.target.name(owner)
                    && (policy.feelings || d.observation.kind == Facet::Trait)
                    && row.key.0.rsplit_once('/').is_some_and(|(k, _)| {
                        k == o.key
                            || (d.observation.kind == Facet::Trait
                                && k.strip_suffix("/traits") == Some(o.key.as_str()))
                    })
            }) {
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
            // Edits writes the replacement before its verdict, potentially
            // across a restart. Only that exact earlier claim is exempt.
            corrected.get(&key).is_none_or(|&(cutoff, replacement)| {
                d.support.claim == replacement || d.support.claim > cutoff
            })
        });
        Ok(result)
    }
}
