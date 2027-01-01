// SPDX-License-Identifier: AGPL-3.0-only
//! Follow the two independent seat cursors. Past has no cursor, so remember
//! which revisions were applied, never the words themselves.
use super::{Engine, NAME, record};
use crate::mind::{
    claim::{Moment, Ref},
    form::Acts,
    ports::{Batch, EmbeddingSpace, Item, JournalDelta, Mark, Said},
    recall::both,
};
use psys_outlets::{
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
pub(super) use pending::in_shadow;
mod revisions;
#[cfg(test)]
mod tests;
mod vectors;

pub(super) const PAGE: usize = 256;
/// Each reread takes a fresh list of runs, so one is almost always enough.
const STALE_READS: usize = 3;

/// One of the two vector indexes. Each has its own model and its own gaps.
#[derive(Clone, Copy)]
enum Index {
    Main,
    Shadow,
}

/// Whose gaps a follow fills.
#[derive(Clone, Copy)]
struct Recover {
    main: bool,
    shadow: bool,
}

/// How one try at a current view went.
enum Pass {
    Current(Followed),
    /// The view moved. Its cursors have to be read again.
    Raced,
    /// The journal no longer holds a listed run in that revision.
    Stale,
}

#[derive(Clone, Copy)]
pub(super) struct NoteBudget {
    pub deadline: Instant,
    pub embed_by: Option<Instant>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Followed {
    pub missing_vectors: usize,
    /// The same for the shadow index, whose gaps are its own.
    pub missing_shadow: usize,
}

pub(super) struct Talk {
    pub source: SourceRef,
    pub at: Moment,
    pub lines: Vec<Said>,
    /// What the tools in `lines` were asked to do.
    pub acts: Acts,
    // Key by place so filtering withdrawn or covered lines cannot shift cuts.
    // Within an exchange retain the original stretch offset, independent
    // of how many other stretches were read in this pass.
    pub groups: HashMap<u64, (psys_outlets::past::LineGroup, usize)>,
}

/// An ended run as `follow` indexed it: which lines it holds, without their words.
pub(super) struct Run {
    source: SourceRef,
    pub at: Moment,
    pub lines: Arc<[Ref]>,
}

#[derive(Default)]
pub(super) struct SyncState(Mutex<HashMap<Owner, Arc<Progress>>>);

#[derive(Default)]
pub(super) struct Progress {
    mark: Mark,
    revisions: revisions::Revisions,
    joint: bool,
    pairs: super::link::Pairs,
    stretches: HashMap<SourceRef, journal::Position>,
    next_place: HashMap<String, u64>,
    witness: Option<Ref>,
}

impl Progress {
    /// The conversation that a run belongs to.
    pub fn session(&self, run: &SourceRef) -> Option<&str> {
        self.stretches.get(run).map(|run| run.session.as_str())
    }

    /// Whether this line is still said. `fallen` was withdrawn.
    pub fn stands(&self, line: &Ref, fallen: &HashSet<String>) -> bool {
        self.revisions.originals.stands(line, fallen)
    }
}

/// How many slots have no vector.
fn empty(batch: &Batch) -> usize {
    batch.said.iter().filter(|(_, v)| v.is_empty()).count()
        + batch.claims.iter().filter(|(_, _, v)| v.is_empty()).count()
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
        let mut talks = self.standing_talks(owner, &ended).await?;
        talks.retain(|talk| !talk.lines.is_empty());
        Ok(talks)
    }

    /// These talks without their withdrawn lines. A withdrawn talk has no lines left.
    pub(super) async fn standing_talks(
        &self,
        owner: &Owner,
        ended: &[(SourceRef, At)],
    ) -> Result<Vec<Talk>, WorkerError> {
        let (mut talks, _) = self
            .journal(owner, ended, &HashMap::new(), &Cancel::default(), None)
            .await?;
        let sources: Vec<_> = talks
            .iter()
            .flat_map(|talk| {
                std::iter::once(talk.source.clone())
                    .chain(talk.lines.iter().map(|line| SourceRef::from(&line.source)))
            })
            .collect();
        let fallen = self.fallen_ids(&sources).await?;
        for talk in &mut talks {
            let gone = fallen.contains(&talk.source.id);
            talk.lines
                .retain(|line| !gone && !fallen.contains(&line.source.id));
        }
        Ok(talks)
    }

    /// The run that came right before this one in the same conversation.
    pub(super) fn run_before(
        &self,
        owner: &Owner,
        ended: &[(SourceRef, At)],
        run: &SourceRef,
    ) -> Result<Option<(SourceRef, At)>, WorkerError> {
        let saved = self.progress(owner)?;
        let Some(here) = saved.stretches.get(run) else {
            return Ok(None);
        };
        let earlier = ended.iter().filter_map(|run| {
            let there = saved.stretches.get(&run.0)?;
            let before =
                there.session == here.session && !there.lines.is_empty() && there.end <= here.start;
            before.then_some((there.end, run))
        });
        Ok(earlier
            .max_by_key(|(end, _)| *end)
            .map(|(_, run)| run.clone()))
    }

    /// A withdrawal applies to every revision of an identity.
    async fn fallen_ids(&self, sources: &[SourceRef]) -> Result<HashSet<String>, WorkerError> {
        let mut fallen = HashSet::new();
        for chunk in sources.chunks(PAGE) {
            let found = self.seat.fallen(chunk).await.map_err(unsure)?;
            fallen.extend(found.into_iter().map(|s| s.id));
        }
        Ok(fallen)
    }

    /// The runs behind [`Engine::talks`], withdrawn ones included. Only a run that the last
    /// follow did not index is read from the journal.
    pub(super) async fn runs(
        &self,
        owner: &Owner,
        ended: &[(SourceRef, At)],
    ) -> Result<Vec<Run>, WorkerError> {
        let saved = self.progress(owner)?;
        let (_, mut positions) = self
            .journal(owner, ended, &saved.stretches, &Cancel::default(), None)
            .await?;
        let runs = ended.iter().filter_map(|(source, at)| {
            Some(Run {
                lines: positions.remove(source)?.lines,
                source: source.clone(),
                at: journal::past_time(self.past_epoch, *at),
            })
        });
        Ok(runs.collect())
    }

    /// The end of the latest run that still has a line, and one in `local` if that is given.
    pub(super) async fn latest(
        &self,
        runs: &[Run],
        local: Option<&HashSet<String>>,
    ) -> Result<Option<Moment>, WorkerError> {
        let mut runs: Vec<_> = runs.iter().collect();
        runs.sort_by_key(|run| std::cmp::Reverse(run.at));
        for run in runs {
            let mut sources = vec![run.source.clone()];
            let here = |line: &&Ref| local.is_none_or(|ids| ids.contains(&line.id));
            sources.extend(run.lines.iter().filter(here).map(SourceRef::from));
            if sources.len() == 1 {
                continue;
            }
            let fallen = self.fallen_ids(&sources).await?;
            if !fallen.contains(&run.source.id)
                && sources[1..].iter().any(|line| !fallen.contains(&line.id))
            {
                return Ok(Some(run.at));
            }
        }
        Ok(None)
    }

    /// The words of these lines, as far as they stand in one of the runs. The view can hold
    /// others that no run contains.
    pub(super) async fn words(
        &self,
        owner: &Owner,
        runs: &[Run],
        wanted: &HashSet<&Ref>,
    ) -> Result<HashMap<Ref, String>, WorkerError> {
        if wanted.is_empty() {
            return Ok(HashMap::new());
        }
        let mut found = Vec::new();
        for run in runs {
            let lines = run.lines.iter().filter(|line| wanted.contains(line));
            found.extend(lines.map(|line| (&run.source, line)));
        }
        let sources: Vec<_> = found
            .iter()
            .flat_map(|(run, line)| [(*run).clone(), SourceRef::from(*line)])
            .collect();
        let fallen = self.fallen_ids(&sources).await?;
        found.retain(|(run, line)| !fallen.contains(&run.id) && !fallen.contains(&line.id));
        let lines: Vec<_> = found.into_iter().map(|(_, line)| line.clone()).collect();
        if lines.is_empty() {
            return Ok(HashMap::new());
        }
        let said = self.view.lines(owner, &lines, 0).await.map_err(unsure)?;
        Ok(said.into_iter().map(|l| (l.source, l.text)).collect())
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
        revisions: &mut revisions::Revisions,
        mut after: u64,
    ) -> Result<(bool, crate::mind::ports::PeerRows), WorkerError> {
        let mut peers = Vec::new();
        let mut joint = false;
        loop {
            running(cancel)?;
            let rows = self
                .seat
                .read(NAME, owner, after, PAGE)
                .await
                .map_err(unsure)?;
            if rows.is_empty() {
                break;
            }
            for row in rows {
                if row.seq <= after || row.owner != *owner || row.engine != NAME {
                    return Err(WorkerError("invalid record stream".into()));
                }
                after = row.seq;
                let live = revisions.visit(&row)?;
                if row.seq > batch.upto.record {
                    if live {
                        joint |= super::link::joint_link(&row)?;
                        if row.proposal.kind == super::kind::PEER {
                            let entry = super::peer::PeerEntry::stored(owner, &row.proposal)?;
                            peers.extend(entry.map(|entry| (row.seq, entry)));
                        }
                        let known = batch.claims.len();
                        append(batch, owner, row)?;
                        for (_, claim, _) in &mut batch.claims[known..] {
                            self.relabel(owner, claim);
                        }
                    } else {
                        batch.upto.record = row.seq;
                    }
                }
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
        Ok((joint, peers))
    }

    pub(super) async fn embedding_space(&self, owner: &Owner) -> Result<EmbeddingSpace, Unsure> {
        match &self.embed {
            Some(embed) => {
                self.view
                    .bind_embedding(owner, embed.name(), embed.dims())
                    .await
            }
            None => Ok(EmbeddingSpace::Compatible),
        }
    }

    /// Whether the shadow index can serve this engine's shadow model.
    pub(super) async fn shadow_ready(&self, owner: &Owner) -> Result<bool, Unsure> {
        let Some(shadow) = &self.shadow else {
            return Ok(false);
        };
        let bound = self.view.bind_shadow(owner, shadow.name(), shadow.dims());
        Ok(bound.await? == EmbeddingSpace::Compatible)
    }

    /// Index new original lines, committed claims and verdicts in one apply.
    /// An incompatible model is reported after text indexing succeeds.
    /// Failed embeddings leave the words searchable and are retried by identity.
    pub async fn follow(&self, owner: &Owner, cancel: &Cancel) -> Result<Followed, WorkerError> {
        running(cancel)?;
        // Only a note's budget can end this without a result.
        let current = self.follow_ended(owner, cancel, None).await?;
        Ok(current.map(|(followed, _)| followed).unwrap_or_default())
    }

    /// Returns the ended runs that the view now covers as well. `None` means
    /// that a note ran out of time before the view was current.
    pub(super) async fn follow_ended(
        &self,
        owner: &Owner,
        cancel: &Cancel,
        note: Option<NoteBudget>,
    ) -> Result<Option<(Followed, Vec<(SourceRef, At)>)>, WorkerError> {
        // Notes checked the space before embedding the question.
        let incompatible = note.is_none()
            && self.embedding_space(owner).await.map_err(unsure)?
                == EmbeddingSpace::RebuildRequired;
        let recover = Recover {
            main: note.is_none() && !incompatible && self.embed.is_some(),
            shadow: note.is_none() && self.shadow_ready(owner).await.map_err(unsure)?,
        };
        let mut stale = 0;
        loop {
            running(cancel)?;
            let ended = self.past.ended(owner).await.map_err(unsure)?;
            let embed_by = note.and_then(|n| n.embed_by);
            let pass = self
                .sync_once(owner, cancel, &ended, embed_by, recover)
                .await?;
            if let Pass::Current(result) = pass {
                if incompatible {
                    return Err(WorkerError(
                        "text indexed; unknown or different embedding space; rebuild the view"
                            .into(),
                    ));
                }
                return Ok(Some((result, ended)));
            }
            // A note after a finished run, such as a switch to plan mode, gives
            // the run a new revision while this reads the old one.
            if matches!(pass, Pass::Stale) {
                stale += 1;
                if stale > STALE_READS {
                    return Err(WorkerError("journal changed during follow".into()));
                }
            }
            // Another apply or a withdrawal raced the fill. Read both cursors anew.
            // Checked only now, so a slow start still gets one try at a current view.
            if note.is_some_and(|budget| crate::mind::now() >= budget.deadline) {
                return Ok(None);
            }
        }
    }

    async fn sync_once(
        &self,
        owner: &Owner,
        cancel: &Cancel,
        ended: &[(SourceRef, At)],
        embed_by: Option<Instant>,
        recover: Recover,
    ) -> Result<Pass, WorkerError> {
        let mark = self.view.mark(owner).await.map_err(unsure)?;
        let previous = self.progress(owner)?;
        let saved = if self.cleared(owner, &previous, mark).await? {
            Arc::default()
        } else {
            previous.clone()
        };
        let mut fresh = journal::Fresh::default();
        // Unchanged stretches are skipped and won't be read from the view.
        fresh.next_place.clone_from(&saved.next_place);
        let (_, stretches) = self
            .journal(owner, ended, &saved.stretches, cancel, Some(&mut fresh))
            .await?;
        if stretches.len() != ended.len() {
            return Ok(Pass::Stale);
        }
        let mut revisions = self.revisions(owner, &saved, &stretches).await?;
        let changed = !Arc::ptr_eq(&saved.revisions.originals, &revisions.originals);
        let replay = (saved.stretches.is_empty() && !stretches.is_empty())
            || saved.stretches.keys().any(|s| !stretches.contains_key(s));
        let mut batch = Batch {
            upto: mark,
            said: fresh.lines,
            ..Batch::default()
        };
        // A different follower may already have advanced the shared view.
        // Local copies still need every withdrawal since our own last follow.
        batch.upto.withdrawal = saved.mark.withdrawal;
        // Reconstruct old dependencies after an edit, including records already
        // in a durable view. Only new records go back through indexing.
        let after = if replay {
            0
        } else {
            saved.mark.record.min(mark.record)
        };
        let (incoming, peers) = self
            .changes(owner, &mut batch, cancel, &mut revisions, after)
            .await?;
        let retired: Vec<_> = if revisions.retired.len() == saved.revisions.retired.len() {
            Vec::new()
        } else {
            revisions
                .retired
                .difference(&saved.revisions.retired)
                .map(Ref::from)
                .collect()
        };
        if !retired.is_empty() {
            running(cancel)?;
            if self.past.ended(owner).await.map_err(unsure)? != ended {
                return Ok(Pass::Stale);
            }
            if !self
                .view
                .retire(owner, mark, &retired)
                .await
                .map_err(unsure)?
            {
                return Ok(Pass::Raced);
            }
        }
        // A shared view can have moved while this engine was offline. In
        // that case our incremental read did not see every link.
        let joint = incoming || saved.joint || mark.record != saved.mark.record;
        if !batch.fallen.is_empty() || !retired.is_empty() {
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
            if !retired.is_empty() {
                // Publish invalidation under the same lock used to accept
                // requests. The view can still be filling vectors afterwards.
                Arc::make_mut(&mut cache.retired).extend(retired.iter().map(SourceRef::from));
            }
            cache.asks.retain(|_, p| {
                !p.step
                    .basis
                    .iter()
                    .any(|s| fallen.contains(s.id.as_str()) || revisions.retired.contains(s))
                    && !p.draw.as_ref().is_some_and(|d| {
                        d.snapshot.iter().any(|s| {
                            fallen.contains(s.source.id.as_str())
                                || revisions.retired.contains(&SourceRef::from(&s.source))
                        })
                    })
            });
        }
        let embed = self.embed.as_ref().filter(|_| embed_by.is_some());
        self.index_vectors(&mut batch, cancel, embed_by, embed)
            .await?;
        running(cancel)?;
        let mut delta = JournalDelta {
            peers,
            expected: mark,
            ..JournalDelta::default()
        };
        if changed {
            for (talk, position) in &stretches {
                if !saved.stretches.contains_key(talk) || replay {
                    delta.include(Ref::from(talk), &position.lines);
                }
            }
        }
        // Even if all lines already exist, attach their stretch to pre-upgrade rows.
        if !delta.revisions.is_empty() || !delta.peers.is_empty() {
            if !self
                .seat
                .fallen_since(batch.upto.withdrawal, 1)
                .await
                .map_err(unsure)?
                .is_empty()
            {
                return Ok(Pass::Raced);
            }
            // A reopened worker replays withdrawals to clear its own caches.
            // They are already in the view when only new lines remain.
            if batch.upto == mark {
                batch.fallen.clear();
            }
            if !self
                .view
                .apply_journal(owner, &batch, &delta)
                .await
                .map_err(unsure)?
            {
                return Ok(Pass::Raced);
            }
        } else if batch.upto != mark {
            match self.view.apply(owner, &batch).await {
                Err(e) if e.0 == crate::mind::ports::STALE_MARK => return Ok(Pass::Raced),
                result => result.map_err(unsure)?,
            }
        }
        // Side by side, so that a slow or absent service never holds up the
        // index that stands in for it.
        let fill = async |wanted, index| match wanted {
            true => self.recover(owner, batch.upto, cancel, index).await,
            false => Ok(Some(0)),
        };
        let (main, shadow) = both(
            fill(recover.main, Index::Main),
            fill(recover.shadow, Index::Shadow),
        )
        .await;
        let (Some(mut missing_vectors), Some(missing_shadow)) = (main?, shadow?) else {
            return Ok(Pass::Raced);
        };
        if !recover.main {
            missing_vectors = empty(&batch);
        }
        let result = Followed {
            missing_vectors,
            missing_shadow,
        };
        if batch.upto == mark
            && batch.fallen.is_empty()
            && batch.said.is_empty()
            && batch.claims.is_empty()
            && Arc::ptr_eq(&saved, &previous)
            && !changed
            && retired.is_empty()
        {
            return Ok(Pass::Current(result));
        }
        let pairs = if joint
            && (batch.upto.withdrawal != 0 || !revisions.retired.is_empty())
            && (batch.upto != saved.mark || !retired.is_empty())
        {
            super::link::Pairs::load(self.seat.as_ref(), owner, batch.upto, self.view.as_ref())
                .await?
        } else {
            saved.pairs.clone()
        };
        let next = Progress {
            mark: batch.upto,
            joint,
            revisions,
            pairs,
            stretches,
            next_place: fresh.next_place,
            witness: fresh.witness.or_else(|| saved.witness.clone()),
        };
        // Never overwrite a concurrent follower's newer journal positions.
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
        Ok(Pass::Current(result))
    }

    async fn fill(&self, owner: &Owner, batch: &Batch, index: Index) -> Result<bool, WorkerError> {
        let vectors: Vec<_> = batch
            .said
            .iter()
            .map(|(l, v)| (Item::Said(l.source.clone()), v))
            .chain(
                batch
                    .claims
                    .iter()
                    .map(|(seq, _, v)| (Item::Claim(*seq), v)),
            )
            .filter(|(_, v)| !v.is_empty())
            .map(|(item, v)| (item, v.clone()))
            .collect();
        if !self
            .seat
            .fallen_since(batch.upto.withdrawal, 1)
            .await
            .map_err(unsure)?
            .is_empty()
        {
            return Ok(false);
        }
        match index {
            Index::Main => self.view.supplement(owner, batch.upto, &[], &vectors),
            Index::Shadow => self.view.fill_shadow(owner, batch.upto, &vectors),
        }
        .await
        .map_err(unsure)
    }

    async fn recover(
        &self,
        owner: &Owner,
        upto: Mark,
        cancel: &Cancel,
        index: Index,
    ) -> Result<Option<usize>, WorkerError> {
        let embed = match index {
            Index::Main => &self.embed,
            Index::Shadow => &self.shadow,
        };
        let mut after = None;
        let mut missing = 0;
        loop {
            running(cancel)?;
            let keys = match index {
                Index::Main => self.view.missing(owner, after.as_ref(), PAGE),
                Index::Shadow => self.view.missing_shadow(owner, after.as_ref(), PAGE),
            }
            .await
            .map_err(unsure)?;
            if keys.is_empty() {
                break;
            }
            let mut refs = Vec::new();
            let mut seqs = Vec::new();
            for key in &keys {
                match key {
                    Item::Said(r) => refs.push(r.clone()),
                    Item::Claim(n) => seqs.push(*n),
                }
            }
            let mut batch = Batch {
                upto,
                ..Batch::default()
            };
            if !refs.is_empty() {
                batch.said = self
                    .view
                    .lines(owner, &refs, 0)
                    .await
                    .map_err(unsure)?
                    .into_iter()
                    .map(|l| (l, vec![]))
                    .collect();
            }
            if !seqs.is_empty() {
                batch.claims = self
                    .view
                    .claims(owner, &seqs)
                    .await
                    .map_err(unsure)?
                    .into_iter()
                    .map(|k| (k.seq, k.claim, vec![]))
                    .collect();
            }
            self.index_vectors(&mut batch, cancel, None, embed.as_ref())
                .await?;
            running(cancel)?;
            if !self.fill(owner, &batch, index).await? {
                return Ok(None);
            }
            missing += empty(&batch);
            if keys.len() < PAGE {
                break;
            }
            after = keys.last().cloned();
        }
        Ok(Some(missing))
    }
}
