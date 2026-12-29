// SPDX-License-Identifier: AGPL-3.0-only
use super::{Data, Seat, SourceRef, sound, standing};
use psyche_outlets::commit::*;

impl Data {
    pub(super) fn finished(&self, step: &Step) -> bool {
        self.finished
            .iter()
            .any(|(_, s)| s.engine == step.engine && s.owner == step.owner && s.key == step.key)
    }

    pub(super) fn withdraw(&mut self, id: &str, off: &str) {
        let Some(revision) = standing(self, id, off) else {
            return;
        };
        self.sources.insert(id.into(), None);
        let mut fallen = vec![SourceRef {
            id: id.into(),
            revision,
        }];
        for r in &self.records {
            let record = format!("record:{}", r.seq);
            if record != id
                && standing(self, &record, off).is_none()
                && !self.falls.iter().any(|(_, s)| s.id == record)
            {
                let source = SourceRef {
                    id: record,
                    revision: 1,
                };
                if off == "double-fall" {
                    for _ in r
                        .proposal
                        .made_from
                        .iter()
                        .filter(|parent| standing(self, &parent.id, off).is_none())
                        .skip(1)
                    {
                        fallen.push(source.clone());
                    }
                }
                fallen.push(source);
            }
        }
        for source in fallen {
            let n = self
                .falls
                .last()
                .map_or(1, |(n, _)| n.checked_add(1).unwrap());
            self.falls.push((n, source));
        }
    }
}

impl Seat {
    pub(super) fn write(
        &self,
        claim: Claim,
        proposals: Vec<Proposal>,
    ) -> Result<Committed, Unsure> {
        let mut d = self.data.lock().unwrap();
        let s = claim.step();
        let e = &d.engines[&s.engine];
        if (!e.on || e.generation != claim.generation()) && self.off != "generation" {
            return Ok(Committed::Refused(Refusal::Stopped));
        }
        if d.finished(s) && !matches!(self.off, "already" | "fence") {
            let numbers = d
                .records
                .iter()
                .filter(|r| r.engine == s.engine && r.owner == s.owner && r.key == s.key)
                .map(|r| r.seq)
                .collect();
            return Ok(Committed::Already(numbers));
        }
        if d.held.get(&s.key).map(|h| h.0) != Some(claim.fence()) && self.off != "fence" {
            return Ok(Committed::Refused(Refusal::NotHeld));
        }
        if self.off != "seen"
            && s.seen.is_some_and(|n| {
                d.finished
                    .iter()
                    .any(|(seq, t)| t.engine == s.engine && t.owner == s.owner && *seq > n)
            })
        {
            return Ok(Committed::Refused(Refusal::Changed));
        }
        if let Err(r) = sound(&d, &s.basis, self.off) {
            return Ok(Committed::Refused(r));
        }
        let mut staged = Vec::with_capacity(proposals.len());
        let mut seq = d.finished.last().map_or(0, |(seq, _)| *seq);
        for p in proposals {
            if self.off != "made_from"
                && let Err(r) = sound(&d, &p.made_from, self.off)
            {
                if self.off == "partial-refusal" {
                    d.records.extend(staged);
                }
                return Ok(Committed::Refused(r));
            }
            seq = seq.checked_add(1).unwrap();
            staged.push(Record {
                seq,
                engine: s.engine.clone(),
                owner: s.owner.clone(),
                key: s.key.clone(),
                proposal: p,
            });
            if std::mem::take(&mut d.interrupt) {
                if self.off == "torn-write" {
                    d.records.extend(staged);
                }
                return Err(Unsure("interrupted after staging one record".into()));
            }
        }
        if staged.is_empty() {
            if self.off == "forget-empty" {
                return Ok(Committed::Written(vec![]));
            }
            seq = seq.checked_add(1).unwrap();
        }
        for r in &staged {
            for source in &r.proposal.made_from {
                d.sources.insert(source.id.clone(), Some(source.revision));
            }
            if matches!(self.off, "basis-read" | "basis-chain") {
                d.basis.insert(r.seq, s.basis.clone());
            }
        }
        let numbers = staged.iter().map(|r| r.seq).collect();
        d.records.extend(staged);
        d.finished.push((seq, s.clone()));
        d.held.remove(&s.key);
        Ok(Committed::Written(numbers))
    }
}
