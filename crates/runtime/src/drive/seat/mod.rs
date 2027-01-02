// SPDX-License-Identifier: AGPL-3.0-only
//! Small synchronous file seat for proof runs. See README.md for storage assumptions.
mod contents;
mod finish;
mod snapshot;

use psys_outlets::{At, BoxFuture, Owner, commit::*, outlets::SourceRef, seat::SourceSeat};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path};

use super::{Disposition, DriverSeat};
use snapshot::Snapshot;

type Policy = dyn Fn(&str, &Owner, &str) -> bool + Send + Sync;

pub struct FileSeat {
    file: Snapshot,
    allows: Box<Policy>,
}

#[derive(Clone, Copy, Default, Serialize, Deserialize)]
#[serde(try_from = "u64", into = "u64")]
struct SnapshotVersion;

impl From<SnapshotVersion> for u64 {
    fn from(_: SnapshotVersion) -> Self {
        1
    }
}

impl TryFrom<u64> for SnapshotVersion {
    type Error = String;

    fn try_from(version: u64) -> Result<Self, String> {
        match version {
            1 => Ok(Self),
            _ => Err(format!(
                "unsupported seat snapshot version {version}, expected 1"
            )),
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct State {
    // Snapshots predating the marker use the same layout.
    #[serde(default)]
    version: SnapshotVersion,
    engines: BTreeMap<String, Engine>,
    sources: BTreeMap<String, Option<u64>>,
    // Older writers require "fence". Refuse them after the first new
    // publication so they cannot create a tombstone without erasure.
    #[serde(rename = "fence_v2", alias = "fence")]
    fence: u64,
    pending: Vec<Attempt>,
    records: Vec<Row>,
    #[serde(default)]
    completed: Vec<Completion>,
    #[serde(default)]
    withdrawals: Sources,
}

#[derive(Serialize, Deserialize)]
struct Completion {
    last: u64,
    work: Work,
    records: Vec<u64>,
}

#[derive(Default, Serialize, Deserialize)]
struct Engine {
    running: bool,
    generation: u64,
    #[serde(default)]
    consecutive: Vec<Streak>,
}

#[derive(Serialize, Deserialize)]
struct Streak {
    owner: [String; 3],
    keys: Vec<String>,
}

impl Engine {
    fn halted(&self, owner: &Owner) -> Option<[StepKey; 3]> {
        let streak = self
            .consecutive
            .iter()
            .find(|s| s.owner == owner_parts(owner))?;
        let [a, b, c] = streak.keys.as_slice() else {
            return None;
        };
        Some([a, b, c].map(|key| StepKey(key.clone())))
    }
    fn give_ups(&self, owner: &Owner) -> u32 {
        let streak = |s: &&Streak| s.owner == owner_parts(owner);
        let keys = self.consecutive.iter().find(streak).map(|s| s.keys.len());
        keys.unwrap_or_default().try_into().unwrap_or(u32::MAX)
    }
    fn clear(&mut self, owner: &Owner) {
        self.consecutive.retain(|s| s.owner != owner_parts(owner));
    }
}

type Sources = Vec<(String, u64)>;

fn sources(list: &[SourceRef]) -> Sources {
    list.iter().map(|s| (s.id.clone(), s.revision)).collect()
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Work {
    engine: String,
    owner: [String; 3],
    key: String,
    basis: Sources,
    seen: Option<u64>,
}

impl Work {
    fn from_step(step: &Step) -> Self {
        Self {
            engine: step.engine.clone(),
            owner: owner_parts(&step.owner).map(String::from),
            key: step.key.0.clone(),
            basis: sources(&step.basis),
            seen: step.seen,
        }
    }

    fn belongs_to(&self, engine: &str, owner: &Owner) -> bool {
        self.engine == engine && self.owner == owner_parts(owner)
    }

    fn matches(&self, step: &Step) -> bool {
        self.key == step.key.0 && self.belongs_to(&step.engine, &step.owner)
    }
}

fn owner_parts(owner: &Owner) -> [&str; 3] {
    [owner.product(), owner.person(), owner.agent()]
}

#[derive(Serialize, Deserialize)]
struct Attempt {
    work: Work,
    generation: u64,
    fence: u64,
    until: u64,
    #[serde(default)]
    hold_ms: u64,
    tries: u64,
}

impl Attempt {
    fn holds(&self, claim: &Claim) -> bool {
        self.fence != 0
            && self.fence == claim.fence()
            && self.generation == claim.generation()
            && self.work == Work::from_step(claim.step())
    }
}

#[derive(Serialize, Deserialize)]
struct Row {
    seq: u64,
    work: Work,
    kind: String,
    at: u64,
    body: String,
    made_from: Sources,
}

impl Row {
    fn source(&self) -> String {
        format!("record:{}", self.seq)
    }

    fn record(&self, owner: &Owner) -> Record {
        Record {
            seq: self.seq,
            engine: self.work.engine.clone(),
            owner: owner.clone(),
            key: StepKey(self.work.key.clone()),
            proposal: Proposal {
                kind: self.kind.clone(),
                at: At(self.at),
                body: psys_outlets::Json(self.body.clone()),
                made_from: self
                    .made_from
                    .iter()
                    .map(|(id, revision)| SourceRef {
                        id: id.clone(),
                        revision: *revision,
                    })
                    .collect(),
            },
        }
    }
}

impl State {
    fn has_state(&self) -> bool {
        !self.engines.is_empty()
            || !self.sources.is_empty()
            || self.fence != 0
            || !self.pending.is_empty()
            || !self.records.is_empty()
            || !self.completed.is_empty()
            || !self.withdrawals.is_empty()
    }

    fn erase_fallen(&mut self) -> bool {
        let mut changed = false;
        for row in &mut self.records {
            if !row.body.is_empty() && self.sources.get(&row.source()) == Some(&None) {
                row.body.clear();
                changed = true;
            }
        }
        changed
    }

    fn upgrade(&mut self) {
        if self.completed.is_empty() {
            self.completed
                .extend(self.records.iter().map(|row| Completion {
                    last: row.seq,
                    work: row.work.clone(),
                    records: vec![row.seq],
                }));
        }
        if self.withdrawals.is_empty() {
            // Old tombstones kept neither the order nor the outside revision.
            for (id, revision) in &self.sources {
                if revision.is_none() && !id.starts_with("record:") {
                    self.withdrawals.push((id.clone(), 0));
                }
            }
            for row in &self.records {
                let id = row.source();
                if self.sources.get(&id) == Some(&None) {
                    self.withdrawals.push((id, 1));
                }
            }
        }
    }

    // An outside journal can introduce a source without first calling put.
    // Only this seat can introduce a record, and a tombstone always wins.
    fn revision(&self, id: &str) -> Result<Option<u64>, Refusal> {
        match self.sources.get(id) {
            Some(Some(revision)) => Ok(Some(*revision)),
            None if !id.starts_with("record:") => Ok(None),
            _ => Err(Refusal::Withdrawn),
        }
    }

    fn check<'a>(&self, refs: impl IntoIterator<Item = &'a SourceRef>) -> Result<(), Refusal> {
        let mut seen = BTreeMap::new();
        for source in refs {
            let id = source.id.as_str();
            let revision = source.revision;
            if self.revision(id)?.is_some_and(|known| {
                revision < known || (id.starts_with("record:") && revision != known)
            }) || seen
                .insert(id, revision)
                .is_some_and(|other| other != revision)
            {
                return Err(Refusal::Changed);
            }
        }
        Ok(())
    }

    fn finished(&self, step: &Step) -> Option<&Completion> {
        self.completed.iter().find(|r| r.work.matches(step))
    }

    fn authorize(&self, claim: &Claim, proposals: &[Proposal]) -> Result<usize, Refusal> {
        let step = claim.step();
        let engine = self.engines.get(&step.engine).ok_or(Refusal::Stopped)?;
        if !engine.running || engine.generation != claim.generation() {
            return Err(Refusal::Stopped);
        }
        let index = self
            .pending
            .iter()
            .position(|a| a.holds(claim))
            .ok_or(Refusal::NotHeld)?;
        self.check(
            step.basis
                .iter()
                .chain(proposals.iter().flat_map(|p| &p.made_from)),
        )?;
        if let Some(seen) = step.seen {
            let latest = self
                .completed
                .iter()
                .rev()
                .find(|r| r.work.belongs_to(&step.engine, &step.owner))
                .map_or(0, |r| r.last);
            if latest != seen {
                return Err(Refusal::Changed);
            }
        }
        Ok(index)
    }
}

fn increment(n: u64) -> Result<u64, Unsure> {
    n.checked_add(1)
        .ok_or_else(|| Unsure("seat counter exhausted".into()))
}

impl FileSeat {
    /// Fixed diagnostic for the host. Do not forward arbitrary file errors.
    pub const LOCK_TIMEOUT: &'static str = "timed out waiting for an engine write or withdrawal";

    /// Check for persisted state without creating or upgrading the snapshot.
    /// Only the reserved lock file may be created. The lock is released on return.
    pub fn has_state(path: impl AsRef<Path>) -> Result<bool, Unsure> {
        Snapshot::has_state(path.as_ref())
    }

    pub fn open(path: impl AsRef<Path>) -> Result<Self, Unsure> {
        Ok(Self {
            file: Snapshot::open(path.as_ref())?,
            allows: Box::new(|_, _, _| true),
        })
    }

    /// Apply a policy to (engine, owner, proposal kind) on this handle.
    pub fn with_kind_policy(
        mut self,
        allows: impl Fn(&str, &Owner, &str) -> bool + Send + Sync + 'static,
    ) -> Self {
        self.allows = Box::new(allows);
        self
    }

    pub fn put(&self, source: &SourceRef) -> Result<(), Unsure> {
        self.file.update_blocking(|state| {
            if source.id.starts_with("record:") || state.check([source]).is_err() {
                return Err(Unsure("reserved, withdrawn or stale source".into()));
            }
            state
                .sources
                .insert(source.id.clone(), Some(source.revision));
            Ok(())
        })
    }

    pub fn withdraw(&self, id: &str) -> Result<(), Unsure> {
        self.file.update_blocking(|state| {
            if id.starts_with("record:") && !state.sources.contains_key(id) {
                return Err(Unsure("unknown record".into()));
            }
            let previous = state.sources.insert(id.into(), None);
            if previous == Some(None) {
                return Ok(());
            }
            state
                .withdrawals
                .push((id.into(), previous.flatten().unwrap_or(0)));
            // Every edge points backwards in commit order. One forward pass
            // marks the entire provenance chain. Basis guards only pending work.
            for row in &state.records {
                if row
                    .made_from
                    .iter()
                    .any(|(id, _)| state.revision(id).is_err())
                {
                    let source = row.source();
                    if let Some(Some(revision)) = state.sources.insert(source.clone(), None) {
                        state.withdrawals.push((source, revision));
                    }
                }
            }
            state.erase_fallen();
            Ok(())
        })
    }

    async fn switch(&self, engine: &str, running: bool) -> Result<u64, Unsure> {
        self.file
            .update(|state| {
                let e = state.engines.entry(engine.into()).or_default();
                if running && e.running {
                    return Ok(e.generation);
                }
                e.generation = increment(e.generation)?;
                e.running = running;
                Ok(e.generation)
            })
            .await
    }
}

impl SourceSeat for FileSeat {
    fn register_source<'a>(&'a self, source: &'a SourceRef) -> BoxFuture<'a, Result<(), Unsure>> {
        Box::pin(async move { self.put(source) })
    }
}

impl RecordReader for FileSeat {
    fn read<'a>(
        &'a self,
        engine: &'a str,
        owner: &'a Owner,
        after: u64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<Record>, Unsure>> {
        Box::pin(async move {
            let state = self.file.read().await?;
            Ok(state
                .records
                .iter()
                .filter(|r| r.seq > after && r.work.belongs_to(engine, owner))
                .filter(|r| state.revision(&r.source()).is_ok())
                .take(limit)
                .map(|r| r.record(owner))
                .collect())
        })
    }

    fn done<'a>(
        &'a self,
        engine: &'a str,
        owner: &'a Owner,
        after: u64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<(u64, StepKey)>, Unsure>> {
        Box::pin(async move {
            Ok(self
                .file
                .read()
                .await?
                .completed
                .into_iter()
                .filter(|r| r.last > after && r.work.belongs_to(engine, owner))
                .take(limit)
                .map(|r| (r.last, StepKey(r.work.key)))
                .collect())
        })
    }

    fn fallen<'a>(
        &'a self,
        sources: &'a [SourceRef],
    ) -> BoxFuture<'a, Result<Vec<SourceRef>, Unsure>> {
        Box::pin(async move {
            let state = self.file.read().await?;
            Ok(sources
                .iter()
                .filter(|s| state.revision(&s.id).is_err())
                .cloned()
                .collect())
        })
    }

    fn fallen_since<'a>(
        &'a self,
        after: u64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<(u64, SourceRef)>, Unsure>> {
        Box::pin(async move {
            Ok(self
                .file
                .read()
                .await?
                .withdrawals
                .into_iter()
                .enumerate()
                .skip(usize::try_from(after).unwrap_or(usize::MAX))
                .take(limit)
                .map(|(index, (id, revision))| (index as u64 + 1, SourceRef { id, revision }))
                .collect())
        })
    }
}

impl Commit for FileSeat {
    fn claim<'a>(
        &'a self,
        step: Step,
        now: At,
        hold_ms: u64,
        max_tries: u8,
    ) -> BoxFuture<'a, Result<Claimed, Unsure>> {
        Box::pin(async move {
            self.file
                .update(|state| {
                    if state.finished(&step).is_some() {
                        return Ok(Claimed::Already);
                    }
                    let Some(e) = state.engines.get(&step.engine).filter(|e| e.running) else {
                        return Ok(Claimed::No(Refusal::Stopped));
                    };
                    if e.halted(&step.owner).is_some() {
                        return Ok(Claimed::No(Refusal::Stopped));
                    }
                    if let Err(reason) = state.check(&step.basis) {
                        return Ok(Claimed::No(reason));
                    }
                    let mut tries = 0;
                    if let Some(i) = state.pending.iter().position(|a| a.work.matches(&step)) {
                        let prior = &state.pending[i];
                        tries = prior.tries;
                        let duration = if prior.hold_ms == 0 {
                            hold_ms
                        } else {
                            prior.hold_ms
                        };
                        if prior.until > now.0 && prior.until - now.0 <= duration.saturating_mul(2)
                        {
                            if prior.generation == e.generation {
                                return Ok(Claimed::Held(At(prior.until)));
                            }
                            // A stop cancelled a live lease. Its late release cannot
                            // reach this replacement, so refund it on takeover.
                            tries -= 1;
                        }
                        state.pending.swap_remove(i);
                    }
                    state.fence = increment(state.fence)?;
                    for source in &step.basis {
                        state
                            .sources
                            .insert(source.id.clone(), Some(source.revision));
                    }
                    state.pending.push(Attempt {
                        work: Work::from_step(&step),
                        generation: e.generation,
                        fence: state.fence,
                        until: now.0.saturating_add(hold_ms),
                        hold_ms,
                        tries: increment(tries)?,
                    });
                    let claim = Claim::issue(step, e.generation, state.fence);
                    Ok(if tries >= u64::from(max_tries) {
                        Claimed::GiveUp(claim)
                    } else {
                        Claimed::Yours(claim)
                    })
                })
                .await
        })
    }

    fn release<'a>(&'a self, claim: Claim) -> BoxFuture<'a, Result<(), Unsure>> {
        Box::pin(async move {
            self.file
                .update(|state| {
                    if let Some(a) = state.pending.iter_mut().find(|a| a.holds(&claim)) {
                        a.tries -= 1;
                        a.until = 0;
                        a.fence = 0;
                    }
                    Ok(())
                })
                .await
        })
    }

    fn commit<'a>(
        &'a self,
        claim: Claim,
        proposals: Vec<Proposal>,
    ) -> BoxFuture<'a, Result<Committed, Unsure>> {
        self.finish_step(claim, proposals, Disposition::Ready)
    }

    fn stop<'a>(&'a self, engine: &'a str) -> BoxFuture<'a, Result<u64, Unsure>> {
        Box::pin(async move { self.switch(engine, false).await })
    }

    fn start<'a>(&'a self, engine: &'a str) -> BoxFuture<'a, Result<u64, Unsure>> {
        Box::pin(async move { self.switch(engine, true).await })
    }
}
