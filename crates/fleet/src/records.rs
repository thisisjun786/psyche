// SPDX-License-Identifier: AGPL-3.0-only
//! What the hub keeps, and what changes it.
use crate::key::Digest;
use psys_contract::compatibility::Tested;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

pub type Labels = BTreeMap<String, String>;

/// The hub selects the tested builds and measures durations in milliseconds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Policy {
    /// The release tested together, or a replacement rehearsed by the host.
    pub tested: Tested,
    /// A holder that says nothing for this long loses its lease.
    pub lease: u64,
    /// Added to the lease before the hub gives up on the holder.
    pub grace: u64,
    /// How long the previous key still works after a rotation. The first use
    /// of the new key ends it earlier.
    pub key_grace: u64,
    /// A node that was silent for this long is shown as offline.
    pub offline: u64,
    /// How often a job may be handed out before a person has to decide.
    pub tries: u64,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            tested: Tested::bundled(),
            lease: 60_000,
            grace: 30_000,
            key_grace: 600_000,
            offline: 45_000,
            tries: 5,
        }
    }
}

/// A one-time permission to join, made by the hub's owner.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Invite {
    pub id: String,
    pub secret: Digest,
    /// Overrides the name the machine gives itself.
    pub name: Option<String>,
    pub labels: Labels,
    pub expires_at: u64,
    /// The node that used it.
    pub node: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Previous {
    pub key: Digest,
    pub until: u64,
}

/// One machine that somebody designated as a worker.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Node {
    pub id: String,
    pub name: String,
    pub key: Digest,
    pub previous: Option<Previous>,
    /// Set by the owner. Jobs are matched against these.
    pub labels: Labels,
    /// Set only when the host joins its own machine without an invitation.
    #[serde(default)]
    pub local: bool,
    /// The version is checked before new work. Only owner labels match job needs.
    pub facts: Labels,
    /// Off means that the machine gets no new work until the owner turns it on.
    pub enabled: bool,
    /// The machine finishes what it holds and gets nothing new.
    pub draining: bool,
    /// The owner asked for a new key and the machine has not made one yet.
    pub rotate: bool,
    pub revoked_at: Option<u64>,
    pub joined_at: u64,
    pub seen_at: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Presence {
    Online,
    Offline,
    /// Online, and finishing what it holds.
    Draining,
    Revoked,
}

impl Node {
    #[must_use]
    pub fn presence(&self, now: u64, policy: &Policy) -> Presence {
        if self.revoked_at.is_some() {
            Presence::Revoked
        } else if now.saturating_sub(self.seen_at) > policy.offline {
            Presence::Offline
        } else if self.draining {
            Presence::Draining
        } else {
            Presence::Online
        }
    }

    /// Whether the machine may be given new work.
    #[must_use]
    pub fn open(&self) -> bool {
        self.enabled && !self.draining && self.revoked_at.is_none()
    }
}

/// Work that the host wants done once.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NewJob {
    /// Chosen by the host. Assigning the same work twice changes nothing.
    pub id: String,
    /// What the runner on the worker reads. The hub never looks inside.
    pub payload: Value,
    /// Labels a node must have.
    #[serde(default)]
    pub needs: Labels,
    /// Only this node may take it.
    #[serde(default)]
    pub node: Option<String>,
    /// The work itself is an act outside, such as a message or a payment. Once
    /// handed out it never moves on without a decision.
    #[serde(default)]
    pub outward: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Queued,
    Running,
    /// The holder fell silent. Nobody knows how far it came.
    Unknown,
    Succeeded,
    Failed,
    /// Asked to stop, and everything it started is confirmed to have ended.
    Stopped,
    /// The owner gave up on it. Nothing says that it ended.
    Abandoned,
}

impl Phase {
    #[must_use]
    pub fn settled(self) -> bool {
        !matches!(self, Self::Queued | Self::Running | Self::Unknown)
    }
}

/// What a person sees. Unlike [`Phase`] it says when a stop is still open.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Shown {
    Queued,
    Running,
    /// Nobody knows how far it came. It moves to another worker by itself.
    Moving,
    /// Nobody knows how far it came, and repeating it could do harm.
    NeedsDecision,
    /// The only computer that may take it was removed. It waits until somebody
    /// names another one with [`Command::Reassign`].
    NeedsNode,
    /// Its computer cannot tell whether the run has ended. Look there, end what
    /// is left and say so with [`Decision::Ended`].
    NeedsCheck,
    /// Asked to stop. Something may still be at work.
    Stopping,
    Succeeded,
    Failed,
    Stopped,
    Abandoned,
}

/// How a process or a run ended.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Exit {
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default)]
    pub signal: Option<i32>,
    #[serde(default)]
    pub note: Option<String>,
}

impl Exit {
    pub fn note(text: impl Into<String>) -> Self {
        Self {
            note: Some(text.into()),
            ..Self::default()
        }
    }
}

/// One time the job was handed out. Its number is the fencing token.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Run {
    pub node: String,
    pub claimed_at: u64,
    /// The highest report number that arrived. A repeated one is ignored.
    pub reports: u64,
    /// The worker, or a person who looked there, confirmed that this run and
    /// all it started have ended.
    pub ended: bool,
    /// Why the worker cannot tell whether it has ended. Only a person can.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unconfirmed: Option<String>,
}

/// An act outside, recorded before it starts ([0004]).
///
/// [0004]: https://github.com/thisisjun786/psyche/blob/main/docs/decisions/0004-check-before-retry.md
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Act {
    pub epoch: u64,
    /// Only the original request may repeat a begin after a lost answer.
    /// Older records have no ID, so no new request can match them.
    #[serde(default)]
    pub attempt: String,
    pub state: ActState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActState {
    /// It may have happened.
    Begun,
    Done,
    /// It is certain that it did not happen.
    NotDone,
}

/// The result of an earlier holder, or one that arrived after a stop while an
/// earlier holder was still at work. Kept to compare, never as the job's result.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Late {
    pub node: String,
    pub epoch: u64,
    pub at: u64,
    pub ok: bool,
    pub result: Value,
}

/// Where the owner sent a job after it was assigned.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    /// Any computer with the right labels.
    Any,
    Node(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Job {
    /// As the host assigned it. It stays the same, so that the host can repeat
    /// the assignment after a lost answer.
    #[serde(flatten)]
    pub work: NewJob,
    /// Replaces [`NewJob::node`] once the owner chose again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<Target>,
    /// The only computer that may take it was removed for good.
    #[serde(default)]
    pub stranded: bool,
    pub phase: Phase,
    /// The latest fencing token. It only rises. 0 means never handed out.
    pub epoch: u64,
    /// When the current holder's lease ends.
    pub lease_until: u64,
    pub assigned_at: u64,
    pub stop_at: Option<u64>,
    pub runs: BTreeMap<u64, Run>,
    pub acts: BTreeMap<String, Act>,
    pub result: Option<Value>,
    pub late: Vec<Late>,
    /// The epoch of the last decision. Tries are counted from there.
    pub decided: u64,
    /// Transitions so far. It numbers the receipts.
    pub receipts: u64,
}

impl Job {
    /// The only node that may take it, if there is one.
    #[must_use]
    pub fn only(&self) -> Option<&str> {
        match &self.target {
            None => self.work.node.as_deref(),
            Some(Target::Any) => None,
            Some(Target::Node(node)) => Some(node),
        }
    }

    /// Whether the present run waits for a person to look at its computer.
    #[must_use]
    pub fn unconfirmed(&self) -> bool {
        let run = self.runs.get(&self.epoch);
        run.is_some_and(|run| !run.ended && run.unconfirmed.is_some())
    }

    /// Whether another worker may start over without anybody checking first.
    #[must_use]
    pub fn repeatable(&self, policy: &Policy) -> bool {
        !self.work.outward
            && self.acts.values().all(|act| act.state == ActState::NotDone)
            && self.epoch - self.decided < policy.tries
    }

    /// The runs that nobody has confirmed as ended.
    pub fn loose(&self) -> impl Iterator<Item = (u64, &Run)> {
        self.runs
            .iter()
            .filter(|(_, run)| !run.ended)
            .map(|(epoch, run)| (*epoch, run))
    }

    /// A stop was asked for, and something may still be at work. That can also
    /// be an earlier holder of a job that has its result.
    #[must_use]
    pub fn stopping(&self) -> bool {
        self.stop_at.is_some()
            && self.phase != Phase::Abandoned
            && (!self.phase.settled() || self.loose().next().is_some())
    }

    /// Whether the hub still has something to do for it.
    #[must_use]
    pub fn open(&self) -> bool {
        !self.phase.settled() || self.stopping()
    }

    #[must_use]
    pub fn shown(&self, policy: &Policy) -> Shown {
        match self.phase {
            _ if self.stopping() => Shown::Stopping,
            Phase::Succeeded => Shown::Succeeded,
            Phase::Failed => Shown::Failed,
            Phase::Stopped => Shown::Stopped,
            Phase::Abandoned => Shown::Abandoned,
            Phase::Queued if self.stranded => Shown::NeedsNode,
            Phase::Queued => Shown::Queued,
            Phase::Running if self.unconfirmed() => Shown::NeedsCheck,
            Phase::Running => Shown::Running,
            Phase::Unknown if !self.repeatable(policy) => Shown::NeedsDecision,
            Phase::Unknown if self.stranded => Shown::NeedsNode,
            Phase::Unknown => Shown::Moving,
        }
    }
}

/// One transition of one job. A host keeps its own journal in step with these:
/// it writes them in the transaction that made them, or it takes them from the
/// ledger later and remembers each `id`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Receipt {
    /// The same transition always has the same ID, and no other has it.
    pub id: String,
    pub job: String,
    pub epoch: u64,
    pub at: u64,
    pub event: Event,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Event {
    Assigned,
    Claimed {
        node: String,
    },
    Progress {
        node: String,
        body: Value,
    },
    Act {
        name: String,
        state: ActState,
    },
    /// The holder fell silent or was removed.
    Lapsed {
        node: String,
    },
    /// The holder came back before anybody else took over.
    Returned {
        node: String,
    },
    /// The holder ended without a result, and the job waits for another one.
    Requeued {
        node: String,
        exit: Exit,
    },
    /// The holder ended without a result, and repeating needs a decision.
    Interrupted {
        node: String,
        exit: Exit,
    },
    Finished {
        node: String,
        ok: bool,
        result: Value,
    },
    /// A result to compare arrived. It is not the job's result. See [`Late`].
    Late {
        node: String,
        ok: bool,
        result: Value,
    },
    StopAsked,
    /// A run is confirmed to have ended after a stop. Others may be at work.
    RunEnded {
        node: String,
        exit: Exit,
    },
    Stopped,
    Decided {
        decision: Decision,
    },
    /// The owner chose another node, or any fitting one.
    Reassigned {
        node: Option<String>,
    },
}

/// What the owner found out about a job that nobody could settle.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    /// It did not happen, or doing it again is fine.
    Retry,
    /// It did happen, with this result.
    Done { result: Value },
    /// Every machine that held it was checked, and nothing of it runs there.
    /// A worker that could not tell this by itself hears of it and goes on.
    /// While the job is held, or needs nothing else, this speaks only of the
    /// runs that are unconfirmed.
    Ended,
    /// Give up. This does not claim that anything has ended. A job that has its
    /// result keeps it, and only its open stop is given up.
    Abandon,
}

/// Which node speaks, and the digest of the key it showed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Proof {
    pub node: String,
    pub key: Digest,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Enroll {
    pub invite: String,
    pub secret: crate::key::Secret,
    /// The digest of the key that the machine made for itself.
    pub key: Digest,
    pub name: String,
    #[serde(default)]
    pub facts: Labels,
}

/// A job that a worker still answers for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Held {
    pub job: String,
    pub epoch: u64,
    /// The worker is ending it or has already ended it.
    pub ending: bool,
    /// Why the worker cannot tell whether it has ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unconfirmed: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Poll {
    /// The running worker can change while its identity stays the same.
    #[serde(default)]
    pub version: Option<String>,
    pub held: Vec<Held>,
    /// How many more jobs the worker can take.
    pub room: usize,
    /// How long the hub may hold the answer back while there is nothing to say.
    pub wait: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Offer {
    pub job: String,
    pub epoch: u64,
    pub payload: Value,
}

/// The hub's answer to a poll.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Orders {
    pub offers: Vec<Offer>,
    /// End these runs and confirm it, also if they never arrived.
    pub stops: Vec<(String, u64)>,
    /// A person looked at this computer and found that nothing of these runs is
    /// left, which the worker could not tell.
    #[serde(default)]
    pub ended: Vec<(String, u64)>,
    /// Make a new key.
    pub rotate: bool,
}

impl Orders {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.offers.is_empty() && self.stops.is_empty() && self.ended.is_empty() && !self.rotate
    }
}

/// One line of a worker's spool. `n` rises by one within a run.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Report {
    pub job: String,
    pub epoch: u64,
    pub n: u64,
    pub body: Body,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Body {
    Progress(Value),
    /// What became of an act that was begun.
    Act {
        name: String,
        done: bool,
    },
    /// The work has a result, and everything it started has ended.
    Finished {
        ok: bool,
        result: Value,
    },
    /// The work has no result, and everything it started has ended.
    Terminated {
        exit: Exit,
    },
}

impl Body {
    #[must_use]
    pub fn last(&self) -> bool {
        matches!(self, Self::Finished { .. } | Self::Terminated { .. })
    }
}

/// The hub's answer to one report. The worker drops the report after any of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ack {
    Committed,
    /// It had arrived before.
    Repeated,
    /// The run is not the job's current one. The report changed no result.
    Stale,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NodeChange {
    Enabled(bool),
    Draining(bool),
    Labels(Labels),
    /// Ask the machine for a new key.
    Rotate,
    /// Refuse the machine from now on and take its jobs back.
    Revoke,
}

/// Everything that can happen to the ledger.
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    Invite(Invite),
    /// The hub's own machine. It joins without an invitation.
    Local {
        id: String,
        name: String,
        key: Digest,
        facts: Labels,
    },
    Change {
        node: String,
        change: NodeChange,
    },
    Nodes,
    Assign(NewJob),
    Stop {
        job: String,
    },
    Decide {
        job: String,
        decision: Decision,
    },
    /// Let another node take a job that nobody holds, or any fitting one.
    Reassign {
        job: String,
        node: Option<String>,
    },
    /// Drop a job that is not open any more. Its ID stays taken.
    Forget {
        job: String,
    },
    Job {
        job: String,
    },
    /// Settled jobs too, or only the open ones.
    Jobs {
        all: bool,
    },
    /// Take jobs from holders that fell silent.
    Sweep,
    /// The hub was away. Give every holder a full lease to come back.
    Wake,
    /// The oldest receipts that the host has not settled.
    Receipts {
        limit: u32,
    },
    /// The host has recorded these.
    Settle {
        receipts: Vec<String>,
    },
    Enroll {
        node: String,
        enroll: Enroll,
    },
    Rotate {
        by: Proof,
        key: Digest,
    },
    /// `first` renews leases. Later looks within one long poll do not, since
    /// they do not prove that the worker is still there.
    Poll {
        by: Proof,
        poll: Poll,
        first: bool,
    },
    Begin {
        by: Proof,
        job: String,
        epoch: u64,
        act: String,
        attempt: String,
    },
    Report {
        by: Proof,
        reports: Vec<Report>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Reply {
    Done,
    Node(Box<Node>),
    Nodes(Vec<Node>),
    Job(Box<Job>),
    Jobs(Vec<Job>),
    Receipts(Vec<Receipt>),
    Orders(Orders),
    Acks(Vec<Ack>),
}
