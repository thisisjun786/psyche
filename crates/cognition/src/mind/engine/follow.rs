// SPDX-License-Identifier: MIT
//! Follow the two independent seat cursors. Past has no cursor, so remember
//! which revisions were applied, never the words themselves.
use super::{Engine, NAME, moment, record};
use crate::mind::{
    claim::Ref,
    ports::{Batch, Mark, Said},
};
use psyche_outlets::{
    At, Cancel, Owner,
    commit::{Record, Unsure},
    outlets::SourceRef,
    run::WorkerError,
};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::Instant,
};

mod journal;
mod pending;
#[cfg(test)]
mod tests;
mod vectors;

const PAGE: usize = 256;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Followed {
    pub missing_vectors: usize,
}

pub(super) struct Talk {
    pub source: SourceRef,
    pub at: At,
    pub lines: Vec<Said>,
}

#[derive(Default)]
pub(super) struct SyncState(Mutex<HashMap<Owner, Arc<Progress>>>);

#[derive(Default)]
struct Progress {
    mark: Mark,
    joint: bool,
    pairs: super::link::Pairs,
    stretches: HashMap<SourceRef, journal::Position>,
    witness: Option<Ref>,
    retry_lines: Vec<Ref>,
    retry_claims: Vec<u64>,
    pending: pending::Supplement,
}

fn unsure(error: Unsure) -> WorkerError {
    WorkerError(error.0)
}

fn running(cancel: &Cancel) -> Result<(), WorkerError> {
    if cancel.is_cancelled() {
        return Err(WorkerError("follow cancelled".into()));
    }
    Ok(())
}

fn append(batch: &mut Batch, owner: &Owner, row: Record) -> Result<(), WorkerError> {
    if row.seq <= batch.upto.record || row.owner != *owner || row.engine != NAME {
        return Err(WorkerError("invalid record stream".into()));
    }
    let body = &row.proposal.body.0;
    match row.proposal.kind.as_str() {
        super::kind::CLAIM => {
            let claim = serde_json::from_str(body).map_err(|e| WorkerError(e.to_string()))?;
            batch.claims.push((row.seq, claim, Vec::new()));
        }
        super::kind::VERDICT => {
            let verdict = serde_json::from_str(body).map_err(|e| WorkerError(e.to_string()))?;
            batch.verdicts.push((row.seq, verdict));
        }
        _ => {} // Doubts and omissions also occupy a sequence number.
    }
    batch.upto.record = row.seq;
    Ok(())
}

impl Engine {
    pub(super) async fn talks(&self, owner: &Owner) -> Result<Vec<Talk>, WorkerError> {
        let ended = self.past.ended(owner).await.map_err(unsure)?;
        self.live_talks(owner, &ended).await
    }

    pub(super) async fn live_talks(
        &self,
        owner: &Owner,
        ended: &[(SourceRef, At)],
    ) -> Result<Vec<Talk>, WorkerError> {
        let (mut talks, _) = self
            .journal(owner, ended, &HashMap::new(), &Cancel::default())
            .await?;
        let sources: Vec<_> = talks
            .iter()
            .flat_map(|talk| {
                std::iter::once(talk.source.clone())
                    .chain(talk.lines.iter().map(|line| SourceRef::from(&line.source)))
            })
            .collect();
        let mut fallen = HashSet::new();
        for chunk in sources.chunks(PAGE) {
            fallen.extend(
                self.seat
                    .fallen(chunk)
                    .await
                    .map_err(unsure)?
                    .into_iter()
                    .map(|s| s.id),
            );
        }
        talks.retain_mut(|talk| {
            talk.lines.retain(|line| !fallen.contains(&line.source.id));
            !fallen.contains(&talk.source.id) && !talk.lines.is_empty()
        });
        Ok(talks)
    }

    async fn cleared(
        &self,
        owner: &Owner,
        saved: &Progress,
        mark: Mark,
    ) -> Result<bool, WorkerError> {
        if mark.record < saved.mark.record || mark.withdrawal < saved.mark.withdrawal {
            return Ok(true);
        }
        // A lines-only view has the same mark before and after clear().
        if mark == Mark::default()
            && saved.pending.lines.is_empty()
            && let Some(line) = &saved.witness
            && self
                .view
                .lines(owner, std::slice::from_ref(line), 0)
                .await
                .map_err(unsure)?
                .is_empty()
        {
            return Ok(true);
        }
        Ok(false)
    }

    async fn changes(
        &self,
        owner: &Owner,
        batch: &mut Batch,
        cancel: &Cancel,
    ) -> Result<bool, WorkerError> {
        let mut joint = false;
        loop {
            running(cancel)?;
            let rows = self
                .seat
                .read(NAME, owner, batch.upto.record, PAGE)
                .await
                .map_err(unsure)?;
            if rows.is_empty() {
                break;
            }
            for row in rows {
                joint |= super::link::joint_link(&row)?;
                append(batch, owner, row)?;
            }
        }
        loop {
            running(cancel)?;
            let falls = self
                .seat
                .fallen_since(batch.upto.withdrawal, PAGE)
                .await
                .map_err(unsure)?;
            if falls.is_empty() {
                break;
            }
            for (seq, source) in falls {
                if seq <= batch.upto.withdrawal {
                    return Err(WorkerError("withdrawals out of order".into()));
                }
                batch.upto.withdrawal = seq;
                batch.fallen.push(Ref::from(&source));
            }
        }
        Ok(joint)
    }

    /// Index new original lines, committed claims and verdicts in one apply.
    /// Failed embeddings leave the words searchable and are retried by identity.
    pub async fn follow(&self, owner: &Owner, cancel: &Cancel) -> Result<Followed, WorkerError> {
        running(cancel)?;
        let ended = self.past.ended(owner).await.map_err(unsure)?;
        self.follow_ended(owner, cancel, &ended, None).await
    }

    pub(super) async fn follow_ended(
        &self,
        owner: &Owner,
        cancel: &Cancel,
        ended: &[(SourceRef, At)],
        embed_by: Option<Instant>,
    ) -> Result<Followed, WorkerError> {
        let mark = self.view.mark(owner).await.map_err(unsure)?;
        let previous = self
            .sync
            .0
            .lock()
            .map_err(|_| WorkerError("follow state".into()))?
            .entry(owner.clone())
            .or_default()
            .clone();
        let saved = if self.cleared(owner, &previous, mark).await? {
            Arc::default()
        } else {
            previous.clone()
        };
        let (talks, stretches) = self.journal(owner, ended, &saved.stretches, cancel).await?;
        let mut batch = Batch {
            upto: mark,
            ..Batch::default()
        };
        // A different follower may already have advanced the shared view.
        // Local copies still need every withdrawal since our own last follow.
        batch.upto.withdrawal = saved.mark.withdrawal;
        batch.said.extend(
            talks
                .into_iter()
                .flat_map(|talk| talk.lines)
                .map(|line| (line, Vec::new())),
        );
        let incoming = self.changes(owner, &mut batch, cancel).await?;
        // A shared view can have moved while this engine was offline. In
        // that case our incremental read did not see every link.
        let joint = incoming || saved.joint || mark.record != saved.mark.record;
        if !batch.fallen.is_empty() {
            let fallen: HashSet<_> = batch.fallen.iter().map(|r| r.id.as_str()).collect();
            let mut pending = self
                .pending
                .lock()
                .map_err(|_| WorkerError("request cache".into()))?;
            self.ledgers
                .lock()
                .map_err(|_| WorkerError("ledger cache".into()))?
                .remove(owner);
            let cache = pending.entry(owner.clone()).or_default();
            cache.withdrawal = cache.withdrawal.max(batch.upto.withdrawal);
            cache.asks.retain(|_, p| {
                !p.step.basis.iter().any(|s| fallen.contains(s.id.as_str()))
                    && !p.draw.as_ref().is_some_and(|d| {
                        d.snapshot
                            .iter()
                            .any(|s| fallen.contains(s.source.id.as_str()))
                    })
            });
        }
        let new_lines: HashSet<_> = batch
            .said
            .iter()
            .map(|(line, _)| line.source.clone())
            .collect();
        if batch.upto != mark {
            batch.said.extend(saved.pending.lines.iter().cloned());
        }
        if self.embed.is_some() {
            self.retry(owner, &saved, &mut batch).await?;
        }
        self.index_vectors(&mut batch, cancel, embed_by).await?;
        running(cancel)?;
        if batch.upto != mark {
            self.view.apply(owner, &batch).await.map_err(unsure)?;
        }
        if batch.upto == mark
            && batch.fallen.is_empty()
            && batch.said.is_empty()
            && batch.claims.is_empty()
            && Arc::ptr_eq(&saved, &previous)
            && stretches.len() == saved.stretches.len()
            && saved.retry_claims.is_empty()
            && saved.retry_lines.is_empty()
        {
            return Ok(Followed::default());
        }
        let pairs = if joint && batch.upto.withdrawal != 0 && batch.upto != saved.mark {
            super::link::Pairs::load(self.seat.as_ref(), owner, batch.upto, self.view.as_ref())
                .await?
        } else {
            saved.pairs.clone()
        };
        let pending = saved
            .pending
            .update(owner, &batch, &new_lines, mark)
            .await?;

        let mut next = Progress {
            mark: batch.upto,
            joint,
            pairs,
            stretches,
            pending,
            witness: batch
                .said
                .first()
                .map(|(line, _)| line.source.clone())
                .or_else(|| saved.witness.clone()),
            ..Progress::default()
        };
        let mut missing_vectors = 0;
        for (line, v) in batch.said {
            if v.is_empty() {
                missing_vectors += 1;
                if self.embed.is_some() {
                    next.retry_lines.push(line.source);
                }
            }
        }
        for (seq, _, v) in batch.claims {
            if v.is_empty() {
                missing_vectors += 1;
                if self.embed.is_some() {
                    next.retry_claims.push(seq);
                }
            }
        }
        // Publish only after apply succeeds. Never overwrite a concurrent
        // follower's retry list with a snapshot taken before its apply.
        let mut owners = self
            .sync
            .0
            .lock()
            .map_err(|_| WorkerError("follow state".into()))?;
        if owners
            .get(owner)
            .is_some_and(|current| Arc::ptr_eq(current, &previous))
        {
            owners.insert(owner.clone(), Arc::new(next));
        }
        Ok(Followed { missing_vectors })
    }

    async fn retry(
        &self,
        owner: &Owner,
        saved: &Progress,
        batch: &mut Batch,
    ) -> Result<(), WorkerError> {
        if !saved.retry_lines.is_empty() {
            let mut seen: HashSet<_> = batch
                .said
                .iter()
                .map(|(line, _)| line.source.clone())
                .collect();
            for refs in saved.retry_lines.chunks(PAGE) {
                for line in self
                    .read_view(owner)?
                    .lines(owner, refs, 0)
                    .await
                    .map_err(unsure)?
                {
                    if seen.insert(line.source.clone()) {
                        batch.said.push((line, Vec::new()));
                    }
                }
            }
        }
        for seqs in saved.retry_claims.chunks(PAGE) {
            for row in self.view.claims(owner, seqs).await.map_err(unsure)? {
                batch.claims.push((row.seq, row.claim, Vec::new()));
            }
        }
        Ok(())
    }
}
