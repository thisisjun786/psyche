// SPDX-License-Identifier: AGPL-3.0-only
//! What the agent concludes about the person lives on the same receipt stream
//! as corrections. The host binds a reason and an independent experience ID to
//! a journal revision. Neither a model nor the absence of a copy link grants
//! that status.
//!
//! Earlier versions also kept what the agent felt and how close the two were.
//! Those records stay in the seat, and every reader here passes over them.
mod dream;
mod sources;

use super::{Engine, NAME, error, kind, ledger::Ledger, moment, record};
use crate::mind::{
    claim::{Confidence, Moment, Quote, Ref},
    ports::PeerRows,
};
use psys_outlets::{
    At, Cancel, Owner,
    commit::{Proposal, Step},
    outlets::SourceRef,
    run::WorkerError,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    ops::Range,
    sync::Arc,
};

#[derive(Clone)]
pub struct Experience {
    /// Stable host identity across retellings, independent of message IDs.
    pub id: u64,
    /// UTF-8 bytes in a confirmed person line that explain it.
    pub reason: Range<usize>,
}

#[derive(Clone)]
pub struct Dreamer {
    pub owner: Owner,
    /// Clock for this background pass, including the time learned.
    pub now: At,
    /// The sessions whose words may support a conclusion about the person.
    pub sessions: BTreeSet<String>,
    pub experiences: BTreeMap<Ref, Experience>,
    world: BTreeMap<Ref, Witnessed>,
    /// Every line of the person counts, without a list of them.
    every: bool,
    /// Raise after the driver exhausts a step to authorize another attempt.
    pub retry: u32,
}

#[derive(Clone)]
struct Witnessed {
    seq: u64,
    at: At,
    fiction: bool,
    what: String,
}

impl Dreamer {
    /// Bind the public account of a host-verified event to a direct response.
    /// The source remains under its original owner. Never import private sides.
    /// `fiction` says that it happened in a fictional space. Whatever rests on
    /// it carries the mark, and a model reads the mark beside the account.
    pub fn witnessed(&mut self, line: Ref, (seq, at): (u64, At), fiction: bool, what: String) {
        let event = Witnessed {
            seq,
            at,
            fiction,
            what,
        };
        self.world.insert(line, event);
    }

    pub fn new(owner: Owner, now: At) -> Self {
        Self {
            owner,
            now,
            sessions: BTreeSet::new(),
            experiences: BTreeMap::new(),
            world: BTreeMap::new(),
            every: false,
            retry: 0,
        }
    }

    /// Conclude from everything that the person said themselves, in every
    /// session, with no list from the host. Each line is one experience and
    /// gives its own reason. Lines that repeat each other count once, and what
    /// was learned last is the clock.
    pub fn every(owner: Owner) -> Self {
        Self {
            every: true,
            ..Self::new(owner, At(0))
        }
    }

    /// The time of a pass over these records.
    fn clock(&self, ledger: &Ledger) -> At {
        let last = ledger.rows.iter().map(|row| row.proposal.at).max();
        last.filter(|_| self.every).unwrap_or(self.now)
    }

    fn covers(&self, line: &Ref) -> bool {
        self.every || self.experiences.contains_key(line)
    }

    fn allows(&self, session: &str) -> bool {
        self.every || self.sessions.contains(session)
    }

    /// What `quote` of the claim `seq` counts as. Without a host to name the
    /// experience it is known by its claim.
    fn experience(&self, seq: u64, quote: &Quote) -> Option<Experience> {
        if let Some(named) = self.experiences.get(&quote.line) {
            return Some(named.clone());
        }
        self.every.then_some(Experience {
            id: seq,
            reason: quote.start as usize..quote.end as usize,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Facet {
    /// A lasting quality or habit of the person.
    Trait,
    /// What the person likes or dislikes.
    Taste,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "SavedSupport")]
pub struct Support {
    pub claim: u64,
    pub deduction: u64,
    pub line: Ref,
    pub session: String,
    pub reason: String,
    pub experience: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub world_record: Option<u64>,
    /// The event in `world_record` happened in a fictional space.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fiction: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedSupport {
    claim: u64,
    deduction: u64,
    line: Ref,
    session: String,
    reason: String,
    experience: u64,
    #[serde(default)]
    world_record: Option<u64>,
    #[serde(default)]
    fiction: Option<bool>,
}

impl From<SavedSupport> for Support {
    fn from(saved: SavedSupport) -> Self {
        Self {
            claim: saved.claim,
            deduction: saved.deduction,
            line: saved.line,
            session: saved.session,
            reason: saved.reason,
            experience: saved.experience,
            world_record: saved.world_record,
            // Before the mark, only the village could be cited.
            fiction: saved.fiction.unwrap_or(saved.world_record.is_some()),
        }
    }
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
            && self.target == owner.person()
            && words(&self.topic)
            && words(&self.text)
            && (2..=dream::LIMIT).contains(&self.evidence.len())
            && self.evidence.iter().all(|e| {
                e.claim > 0
                    && e.claim < e.deduction
                    && (e.world_record.is_some() || !e.fiction)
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

    /// A stored entry about the person, or `None` for a retired kind.
    pub(super) fn stored(owner: &Owner, p: &Proposal) -> Result<Option<Self>, WorkerError> {
        current(owner, p, Self::decode, "invalid peer record")
    }
}

/// Read a stored conclusion. `None` means that an earlier version drew it
/// about the agent itself, a feeling or the relationship.
fn current<T>(
    owner: &Owner,
    p: &Proposal,
    decode: impl Fn(&Owner, &Proposal) -> Option<T>,
    broken: &str,
) -> Result<Option<T>, WorkerError> {
    let row = decode(owner, p);
    if row.is_none() && !retired(owner, p) {
        return Err(error(broken));
    }
    Ok(row)
}

fn retired(owner: &Owner, p: &Proposal) -> bool {
    let Ok(row) = serde_json::from_str::<serde_json::Value>(&p.body.0) else {
        return false;
    };
    let kind = row.get("observation").unwrap_or(&row)["kind"].as_str();
    row["target"] == owner.agent() || matches!(kind, Some("feeling" | "relationship"))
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
    pub person: PeerCard,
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
        let projected = self.view.peer_entries(owner, owner.person()).await;
        let projected = projected
            .map_err(|e| error(&e.0))?
            .map(|rows| rows.into_iter().collect::<BTreeMap<_, _>>());
        let mut latest = BTreeMap::new();
        for row in &ledger.rows {
            if row.proposal.kind == kind::LEFT_OUT
                && row.key.0.starts_with("induce/")
                && moment(row.proposal.at) <= as_of
                && let Some(d) = eligible.rejected_pattern(&row.proposal)
            {
                latest.remove(&(d.observation.kind, d.observation.topic.clone()));
            }
            if row.proposal.kind != kind::PEER {
                continue;
            }
            let Some(entry) = PeerEntry::stored(owner, &row.proposal)? else {
                continue;
            };
            if entry.learned_at > as_of
                || projected
                    .as_ref()
                    .is_some_and(|p| p.get(&row.seq) != Some(&entry))
                || !entry.evidence.iter().all(|e| eligible.matches(&entry, e))
            {
                continue;
            }
            latest.insert((entry.kind, entry.topic.clone()), (row.seq, entry));
        }
        let mut basis = Vec::new();
        for (seq, entry) in latest.values() {
            basis.push(record(*seq));
            basis.extend(entry.sources().iter().map(SourceRef::from));
        }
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
        self.remember(owner, ledger);
        Ok(Some(Cards {
            as_of,
            sessions: policy.sessions.iter().cloned().collect(),
            person: PeerCard {
                observer: owner.agent().into(),
                target: owner.person().into(),
                entries: latest.into_values().collect(),
            },
        }))
    }
}
