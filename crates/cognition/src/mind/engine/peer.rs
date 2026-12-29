// SPDX-License-Identifier: AGPL-3.0-only
//! Private interpretations live on the same receipt stream as corrections.
//! The host binds a reason and an independent experience ID to a journal
//! revision. Neither a model nor the absence of a copy link grants that status.
mod answer;
mod dream;
mod sources;

pub use answer::AnswerCards;

use super::{Engine, NAME, error, kind, moment, record};
use crate::mind::{
    claim::{Confidence, Moment, Ref},
    ports::PeerRows,
};
use psyche_outlets::{
    At, Cancel, Owner,
    commit::{Proposal, Step},
    outlets::SourceRef,
    run::WorkerError,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    ops::Range,
    sync::Arc,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    Observer,
    Person,
}

impl Target {
    fn name(self, owner: &Owner) -> &str {
        match self {
            Self::Observer => owner.agent(),
            Self::Person => owner.person(),
        }
    }
}

#[derive(Clone)]
pub struct Experience {
    /// Stable host identity across retellings, independent of message IDs.
    pub id: u64,
    /// UTF-8 bytes in a confirmed person line that explain the reaction.
    pub reason: Range<usize>,
    pub target: Target,
}

#[derive(Clone)]
pub struct Dreamer {
    pub owner: Owner,
    /// Clock for this background pass, including the time learned.
    pub now: At,
    /// Allowed sessions. False permits only self-observation in that session.
    pub sessions: BTreeMap<String, bool>,
    pub experiences: BTreeMap<Ref, Experience>,
    world: BTreeMap<Ref, Witnessed>,
    /// Raise after the driver exhausts a step to authorize another attempt.
    pub retry: u32,
    /// The host must opt in before the model may infer or deliver affect.
    pub feelings: bool,
}

#[derive(Clone)]
struct Witnessed {
    seq: u64,
    at: At,
    what: String,
}

impl Dreamer {
    /// Bind the public account of a host-verified event to a direct response.
    /// The source remains under its original owner. Never import private sides.
    pub fn witnessed(&mut self, line: Ref, seq: u64, at: At, what: String) {
        self.world.insert(line, Witnessed { seq, at, what });
    }

    pub fn new(owner: Owner, now: At) -> Self {
        Self {
            owner,
            now,
            sessions: BTreeMap::new(),
            experiences: BTreeMap::new(),
            world: BTreeMap::new(),
            retry: 0,
            feelings: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Facet {
    Trait,
    Taste,
    Feeling,
    Relationship,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Support {
    pub claim: u64,
    pub deduction: u64,
    pub line: Ref,
    pub session: String,
    pub reason: String,
    pub experience: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub world_record: Option<u64>,
}

impl Support {
    fn basis(&self) -> Vec<SourceRef> {
        let mut refs = vec![record(self.claim), (&self.line).into()];
        refs.extend(self.world_record.map(record));
        refs.sort();
        refs
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeerEntry {
    pub observer: String,
    pub target: String,
    pub kind: Facet,
    pub topic: String,
    pub text: String,
    pub confidence: Confidence,
    pub learned_at: Moment,
    /// One citation per independent experience. Confidence confers no approval.
    pub evidence: Vec<Support>,
}

fn words(s: &str) -> bool {
    !s.trim().is_empty() && s.len() <= 4096 && !s.contains('\0')
}

impl PeerEntry {
    pub fn sources(&self) -> Vec<Ref> {
        let mut refs: Vec<_> = self
            .evidence
            .iter()
            .flat_map(|e| {
                e.basis()
                    .into_iter()
                    .chain([record(e.deduction)])
                    .map(|r| Ref::from(&r))
            })
            .collect();
        refs.sort();
        refs.dedup();
        refs
    }

    /// Structural checks shared by the writer and durable projections.
    pub fn valid_for(&self, owner: &Owner) -> bool {
        let mut events = HashSet::new();
        let mut lines = HashSet::new();
        let mut records = HashSet::new();
        self.observer == owner.agent()
            && [owner.agent(), owner.person()].contains(&self.target.as_str())
            && words(&self.topic)
            && words(&self.text)
            && (2..=dream::LIMIT).contains(&self.evidence.len())
            && self.evidence.iter().all(|e| {
                e.claim > 0
                    && e.claim < e.deduction
                    && e.world_record
                        .is_none_or(|id| id > 0 && id < e.deduction && records.insert(id))
                    && records.insert(e.claim)
                    && records.insert(e.deduction)
                    && !e.line.id.starts_with("record:")
                    && words(&e.reason)
                    && events.insert(&e.experience)
                    && lines.insert(&e.line.id)
            })
    }

    pub(super) fn decode(owner: &Owner, p: &Proposal) -> Option<Self> {
        let entry: Self = serde_json::from_str(&p.body.0).ok()?;
        (entry.valid_for(owner)
            && entry.learned_at == moment(p.at)
            && entry
                .sources()
                .iter()
                .map(SourceRef::from)
                .eq(p.made_from.iter().cloned()))
        .then_some(entry)
    }
}

pub(crate) fn is_step(step: &Step) -> bool {
    step.key.0.starts_with("deduce/") || step.key.0.starts_with("induce/")
}

pub(crate) fn permits(step: &Step, rows: &[Proposal]) -> bool {
    let [p] = rows else { return false };
    if p.made_from.iter().any(|r| !step.basis.contains(r)) {
        return false;
    }
    match p.kind.as_str() {
        kind::LEFT_OUT => super::valid_metadata(step, p),
        kind::DEDUCTION => {
            step.key.0.starts_with("deduce/") && dream::Deduction::decode(&step.owner, p).is_some()
        }
        kind::PEER => {
            step.key.0.starts_with("induce/") && PeerEntry::decode(&step.owner, p).is_some()
        }
        _ => false,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Audience {
    Answer,
    Child,
    Permission,
}

#[derive(Debug)]
pub struct PeerCard {
    pub observer: String,
    pub target: String,
    /// Seat sequence is the revision. Latest surviving entry per facet and topic.
    pub entries: PeerRows,
}

#[derive(Debug)]
pub struct Cards {
    pub as_of: Moment,
    pub sessions: Vec<String>,
    pub observer: PeerCard,
    pub person: PeerCard,
    experienced: BTreeMap<u64, Moment>,
}

impl Engine {
    pub fn with_dreamer(mut self, policy: Dreamer) -> Self {
        self.dreamer = Some(Arc::new(policy));
        self
    }

    /// Separate answer material, never a fact, work instruction or permission.
    /// The host chooses the audience and rechecks sources before dispatch.
    pub async fn peer_cards(
        &self,
        owner: &Owner,
        audience: Audience,
        as_of: Moment,
    ) -> Result<Option<Cards>, WorkerError> {
        let Some(policy) = self
            .dreamer
            .as_deref()
            .filter(|p| p.owner == *owner && audience == Audience::Answer)
        else {
            return Ok(None);
        };
        self.follow(owner, &Cancel::default()).await?;
        let ledger = self.ledger(owner).await?;
        let eligible = self.peer_sources(policy, &ledger, as_of).await?;
        let mut basis = Vec::new();
        let mut read =
            |target: &str, projected: Option<PeerRows>| -> Result<PeerCard, WorkerError> {
                let mut latest = BTreeMap::new();
                let projected = projected.map(|rows| rows.into_iter().collect::<BTreeMap<_, _>>());
                for row in &ledger.rows {
                    if row.proposal.kind == kind::LEFT_OUT
                        && row.key.0.starts_with("induce/")
                        && moment(row.proposal.at) <= as_of
                        && let Some(d) = eligible.rejected_pattern(&row.proposal)
                        && d.target == target
                    {
                        latest.remove(&(d.observation.kind, d.observation.topic.clone()));
                    }
                    if row.proposal.kind != kind::PEER {
                        continue;
                    }
                    let entry = PeerEntry::decode(owner, &row.proposal)
                        .ok_or_else(|| error("invalid peer record"))?;
                    if entry.target != target
                        || entry.learned_at > as_of
                        || projected
                            .as_ref()
                            .is_some_and(|p| p.get(&row.seq) != Some(&entry))
                        || !entry.evidence.iter().all(|e| eligible.matches(&entry, e))
                    {
                        continue;
                    }
                    latest.insert((entry.kind, entry.topic.clone()), (row.seq, entry));
                }
                for (seq, entry) in latest.values() {
                    basis.push(record(*seq));
                    basis.extend(entry.sources().iter().map(SourceRef::from));
                }
                Ok(PeerCard {
                    observer: owner.agent().into(),
                    target: target.into(),
                    entries: latest.into_values().collect(),
                })
            };
        let load = |target| self.view.peer_entries(owner, target);
        let observer = read(
            owner.agent(),
            load(owner.agent()).await.map_err(|e| error(&e.0))?,
        )?;
        let person = read(
            owner.person(),
            load(owner.person()).await.map_err(|e| error(&e.0))?,
        )?;
        if !self
            .seat
            .done(NAME, owner, ledger.through(), 1)
            .await
            .map_err(|e| error(&e.0))?
            .is_empty()
            || !self
                .seat
                .fallen(&basis)
                .await
                .map_err(|e| error(&e.0))?
                .is_empty()
            || self
                .view
                .has_retired(owner, &basis.iter().map(Ref::from).collect::<Vec<_>>())
                .await
                .map_err(|e| error(&e.0))?
        {
            return Err(error("peer sources changed"));
        }
        Ok(Some(Cards {
            as_of,
            experienced: eligible
                .originals
                .into_iter()
                .map(|(id, o)| (id, o.at))
                .collect(),
            sessions: policy.sessions.keys().cloned().collect(),
            observer,
            person,
        }))
    }
}
