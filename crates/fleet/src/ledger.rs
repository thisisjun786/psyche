// SPDX-License-Identifier: AGPL-3.0-only
//! The rules, and where the records live.
//!
//! [`apply`] makes every decision about nodes, leases and results. It reads and
//! writes through [`Rows`], one open transaction of any store. A host that
//! keeps its own journal in the same database passes a transaction of its own,
//! so that the assignment and the journal commit together or not at all.
use crate::{key::Digest, records::*};
use serde::{Deserialize, Serialize};
use std::{future::Future, pin::Pin};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Why the hub said no. A closed list, so that no answer quotes a secret.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    #[error("this machine's key is not valid")]
    Key,
    #[error("this machine was removed from the hub")]
    Revoked,
    #[error("the invitation is unknown, used or expired")]
    Invite,
    #[error("no such node")]
    NoSuchNode,
    #[error("this worker version has not been tested with the active app and core")]
    Untested,
    #[error("no such job")]
    NoSuchJob,
    #[error("the ID already names other work")]
    ReusedId,
    #[error("a name, a label or a payload is empty or too long")]
    Invalid,
    #[error("the job has moved on, and this run no longer holds it")]
    Stale,
    #[error("the job is stopping")]
    Stopping,
    #[error("this act was begun before, and it may have happened")]
    ActedBefore,
    #[error("the job is not in a state that allows this")]
    State,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Refused(#[from] Refusal),
    /// Nothing is known to have changed. The same command may be sent again.
    #[error("the ledger is unavailable: {0}")]
    Store(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Invite,
    Node,
    Job,
    /// The ID of a job that was dropped. It is never given out again.
    Gone,
}

impl Kind {
    pub const ALL: [Self; 4] = [Self::Invite, Self::Node, Self::Job, Self::Gone];

    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Invite => "invite",
            Self::Node => "node",
            Self::Job => "job",
            Self::Gone => "gone",
        }
    }
}

/// Everything a ledger holds, to move a hub from one store to another.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Contents {
    /// Kind, ID, whether it is open, and the body, in the order of writing.
    pub records: Vec<(Kind, String, bool, String)>,
    /// ID and body, the oldest first.
    pub receipts: Vec<(String, String)>,
}

impl Contents {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.records.is_empty() && self.receipts.is_empty()
    }
}

/// One open transaction. Two transactions on the same hub must not overlap: the
/// store takes one lock for the hub before the first read.
///
/// A record is a text that only this crate reads. `open` marks the ones that a
/// listing of open work has to find.
pub trait Rows: Send {
    fn get<'a>(
        &'a mut self,
        kind: Kind,
        id: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, Error>>;
    /// In the order in which the records were first written.
    fn list(&mut self, kind: Kind, open: bool) -> BoxFuture<'_, Result<Vec<String>, Error>>;
    fn put<'a>(
        &'a mut self,
        kind: Kind,
        id: &'a str,
        open: bool,
        body: &'a str,
    ) -> BoxFuture<'a, Result<(), Error>>;
    fn remove<'a>(&'a mut self, kind: Kind, id: &'a str) -> BoxFuture<'a, Result<(), Error>>;
    /// Keep a receipt until the host settles it.
    fn note<'a>(&'a mut self, id: &'a str, body: &'a str) -> BoxFuture<'a, Result<(), Error>>;
    /// The oldest receipts first.
    fn notes(&mut self, limit: u32) -> BoxFuture<'_, Result<Vec<String>, Error>>;
    fn settle<'a>(&'a mut self, id: &'a str) -> BoxFuture<'a, Result<(), Error>>;
}

/// One command at one moment of the hub's clock.
#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    pub at: u64,
    pub policy: Policy,
    pub command: Command,
}

/// What a command did. `receipts` are already in the ledger. A host that opened
/// the transaction itself can write them to its journal before it commits.
#[derive(Clone, Debug, PartialEq)]
pub struct Applied {
    pub reply: Reply,
    pub receipts: Vec<Receipt>,
}

/// A store that runs [`apply`] in a transaction and commits it.
///
/// Repeating a command whose answer got lost is always safe: jobs, runs and
/// reports carry their own numbers, and a repeated one changes nothing.
pub trait Ledger: Send + Sync {
    fn commit(&self, change: Change) -> BoxFuture<'_, Result<Applied, Error>>;
}

const NAME: usize = 200;
/// A payload or a result. Larger things travel as files.
pub const BODY: usize = 1 << 20;
const LATE: usize = 16;
/// Writing down that a node is alive more often than this helps nobody.
const SEEN: u64 = 5_000;
const DAY: u64 = 86_400_000;

fn store(error: impl std::fmt::Display) -> Error {
    Error::Store(error.to_string())
}

fn named(text: &str) -> Result<(), Refusal> {
    let fits = !text.trim().is_empty() && text.len() <= NAME && !text.contains(char::is_control);
    fits.then_some(()).ok_or(Refusal::Invalid)
}

fn labelled(labels: &Labels) -> Result<(), Refusal> {
    if labels.len() > 64 {
        return Err(Refusal::Invalid);
    }
    labels
        .iter()
        .flat_map(|(k, v)| [k, v])
        .try_for_each(|t| named(t))
}

/// Decide and record one command in the caller's open transaction.
///
/// # Errors
/// After any error the caller rolls the transaction back.
pub async fn apply(rows: &mut dyn Rows, change: &Change) -> Result<Applied, Error> {
    let mut desk = Desk {
        rows,
        now: change.at,
        policy: &change.policy,
        receipts: Vec::new(),
    };
    let reply = desk.run(&change.command).await?;
    Ok(Applied {
        reply,
        receipts: desk.receipts,
    })
}

struct Desk<'a> {
    rows: &'a mut dyn Rows,
    now: u64,
    policy: &'a Policy,
    receipts: Vec<Receipt>,
}

fn read<T: serde::de::DeserializeOwned>(body: &str) -> Result<T, Error> {
    serde_json::from_str(body).map_err(|_| store("a record cannot be read"))
}

fn write(record: &impl Serialize) -> Result<String, Error> {
    serde_json::to_string(record).map_err(store)
}

impl Desk<'_> {
    async fn run(&mut self, command: &Command) -> Result<Reply, Error> {
        match command {
            Command::Invite(invite) => self.invite(invite).await,
            Command::Local {
                id,
                name,
                key,
                facts,
            } => self.local(id, name, key, facts).await,
            Command::Change { node, change } => self.change(node, change).await,
            Command::Nodes => {
                let nodes = self.rows.list(Kind::Node, false).await?;
                let nodes: Result<_, _> = nodes.iter().map(|body| read(body)).collect();
                Ok(Reply::Nodes(nodes?))
            }
            Command::Assign(work) => self.assign(work).await,
            Command::Stop { job } => self.stop(job).await,
            Command::Decide { job, decision } => self.decide(job, decision).await,
            Command::Reassign { job, node } => self.reassign(job, node.as_deref()).await,
            Command::Forget { job } => {
                if self.rows.get(Kind::Gone, job).await?.is_some() {
                    return Ok(Reply::Done);
                }
                if self.job(job).await?.open() {
                    return Err(Refusal::State.into());
                }
                self.rows.remove(Kind::Job, job).await?;
                self.rows.put(Kind::Gone, job, false, "{}").await?;
                Ok(Reply::Done)
            }
            Command::Job { job } => Ok(Reply::Job(Box::new(self.job(job).await?))),
            Command::Jobs { all } => Ok(Reply::Jobs(self.jobs(!all).await?)),
            Command::Sweep => self.sweep().await,
            Command::Wake => {
                let until = self.now.saturating_add(self.policy.lease);
                let nodes = self.rows.list(Kind::Node, false).await?;
                let nodes: Result<Vec<Node>, _> = nodes.iter().map(|body| read(body)).collect();
                let mut gone = nodes?;
                gone.retain(|node| node.revoked_at.is_some());
                for mut job in self.jobs(true).await? {
                    let held = job.phase == Phase::Running && job.lease_until < until;
                    if held {
                        job.lease_until = until;
                    }
                    // An earlier version removed nodes without a word about it.
                    let stranded = job
                        .only()
                        .is_some_and(|only| gone.iter().any(|n| n.id == only));
                    if held || stranded != job.stranded {
                        job.stranded = stranded;
                        self.save(&job).await?;
                    }
                }
                Ok(Reply::Done)
            }
            Command::Receipts { limit } => {
                let notes = self.rows.notes(*limit).await?;
                let notes: Result<_, _> = notes.iter().map(|body| read(body)).collect();
                Ok(Reply::Receipts(notes?))
            }
            Command::Settle { receipts } => {
                for id in receipts {
                    self.rows.settle(id).await?;
                }
                Ok(Reply::Done)
            }
            Command::Enroll { node, enroll } => self.enroll(node, enroll).await,
            Command::Rotate { by, key } => self.rotate(by, key).await,
            Command::Poll { by, poll, first } => self.poll(by, poll, *first).await,
            Command::Begin {
                by,
                job,
                epoch,
                act,
                attempt,
            } => self.begin(by, job, *epoch, act, attempt).await,
            Command::Report { by, reports } => {
                let node = self.node_of(by).await?;
                let mut acks = Vec::with_capacity(reports.len());
                for report in reports {
                    acks.push(self.report(&node, report).await?);
                }
                Ok(Reply::Acks(acks))
            }
        }
    }

    // Records.

    async fn job(&mut self, id: &str) -> Result<Job, Error> {
        match self.rows.get(Kind::Job, id).await? {
            Some(body) => read(&body),
            None => Err(Refusal::NoSuchJob.into()),
        }
    }

    async fn jobs(&mut self, open: bool) -> Result<Vec<Job>, Error> {
        let jobs = self.rows.list(Kind::Job, open).await?;
        jobs.iter().map(|body| read(body)).collect()
    }

    async fn save(&mut self, job: &Job) -> Result<(), Error> {
        let open = job.open();
        self.rows
            .put(Kind::Job, &job.work.id, open, &write(job)?)
            .await
    }

    async fn node(&mut self, id: &str) -> Result<Node, Error> {
        match self.rows.get(Kind::Node, id).await? {
            Some(body) => read(&body),
            None => Err(Refusal::NoSuchNode.into()),
        }
    }

    async fn save_node(&mut self, node: &Node) -> Result<(), Error> {
        let open = node.revoked_at.is_none();
        self.rows
            .put(Kind::Node, &node.id, open, &write(node)?)
            .await
    }

    async fn note(&mut self, job: &mut Job, epoch: u64, event: Event) -> Result<(), Error> {
        job.receipts += 1;
        let receipt = Receipt {
            id: format!("{}/{}", job.work.id, job.receipts),
            job: job.work.id.clone(),
            epoch,
            at: self.now,
            event,
        };
        self.rows.note(&receipt.id, &write(&receipt)?).await?;
        self.receipts.push(receipt);
        Ok(())
    }

    // Nodes.

    async fn invite(&mut self, invite: &Invite) -> Result<Reply, Error> {
        named(&invite.id)?;
        invite.name.as_deref().map_or(Ok(()), named)?;
        labelled(&invite.labels)?;
        if !invite.secret.valid() || invite.node.is_some() {
            return Err(Refusal::Invalid.into());
        }
        // Drop old invitations. A used one stays for a day, in case the answer
        // to the machine got lost.
        for body in self.rows.list(Kind::Invite, false).await? {
            let old: Invite = read(&body)?;
            if old.expires_at.saturating_add(DAY) < self.now {
                self.rows.remove(Kind::Invite, &old.id).await?;
            }
        }
        if let Some(body) = self.rows.get(Kind::Invite, &invite.id).await?
            && read::<Invite>(&body)? != *invite
        {
            return Err(Refusal::ReusedId.into());
        }
        self.rows
            .put(Kind::Invite, &invite.id, true, &write(invite)?)
            .await?;
        Ok(Reply::Done)
    }

    async fn enroll(&mut self, id: &str, enroll: &Enroll) -> Result<Reply, Error> {
        let Some(body) = self.rows.get(Kind::Invite, &enroll.invite).await? else {
            return Err(Refusal::Invite.into());
        };
        let mut invite: Invite = read(&body)?;
        if invite.secret != enroll.secret.digest() {
            return Err(Refusal::Invite.into());
        }
        if let Some(node) = &invite.node {
            // The same machine asks again because it never saw the answer.
            let node = self.node(node).await?;
            return if node.key == enroll.key && node.revoked_at.is_none() {
                Ok(Reply::Node(Box::new(node)))
            } else {
                Err(Refusal::Invite.into())
            };
        }
        if invite.expires_at <= self.now {
            return Err(Refusal::Invite.into());
        }
        let name = invite.name.as_ref().unwrap_or(&enroll.name);
        named(id)?;
        named(name)?;
        labelled(&enroll.facts)?;
        if !enroll.key.valid() {
            return Err(Refusal::Invalid.into());
        }
        let node = self.joined(id, name, &enroll.key, &invite.labels, &enroll.facts);
        self.save_node(&node).await?;
        invite.node = Some(node.id.clone());
        self.rows
            .put(Kind::Invite, &invite.id, false, &write(&invite)?)
            .await?;
        Ok(Reply::Node(Box::new(node)))
    }

    fn joined(&self, id: &str, name: &str, key: &Digest, labels: &Labels, facts: &Labels) -> Node {
        Node {
            id: id.into(),
            name: name.into(),
            key: key.clone(),
            previous: None,
            labels: labels.clone(),
            local: false,
            facts: facts.clone(),
            enabled: true,
            draining: false,
            rotate: false,
            revoked_at: None,
            joined_at: self.now,
            seen_at: self.now,
        }
    }

    async fn local(
        &mut self,
        id: &str,
        name: &str,
        key: &Digest,
        facts: &Labels,
    ) -> Result<Reply, Error> {
        named(id)?;
        named(name)?;
        let mut node = match self.rows.get(Kind::Node, id).await? {
            Some(body) => {
                let old: Node = read(&body)?;
                if old.revoked_at.is_some() {
                    return Err(Refusal::Revoked.into());
                }
                Node {
                    key: key.clone(),
                    previous: None,
                    facts: facts.clone(),
                    seen_at: self.now,
                    ..old
                }
            }
            None => self.joined(id, name, key, &Labels::new(), facts),
        };
        node.local = true;
        self.save_node(&node).await?;
        Ok(Reply::Node(Box::new(node)))
    }

    async fn change(&mut self, id: &str, change: &NodeChange) -> Result<Reply, Error> {
        let mut node = self.node(id).await?;
        if node.revoked_at.is_some() {
            return match change {
                NodeChange::Revoke => Ok(Reply::Node(Box::new(node))),
                _ => Err(Refusal::Revoked.into()),
            };
        }
        match change {
            NodeChange::Enabled(on) => node.enabled = *on,
            NodeChange::Draining(on) => node.draining = *on,
            NodeChange::Labels(labels) => {
                labelled(labels)?;
                node.labels = labels.clone();
            }
            NodeChange::Rotate => node.rotate = true,
            NodeChange::Revoke => {
                node.revoked_at = Some(self.now);
                node.previous = None;
                node.rotate = false;
                for mut job in self.jobs(true).await? {
                    let held = job.phase == Phase::Running && holder(&job) == Some(id);
                    if held {
                        self.lapse(&mut job).await?;
                    }
                    let stranded = job.only() == Some(id);
                    job.stranded |= stranded;
                    if held || stranded {
                        self.save(&job).await?;
                    }
                }
            }
        }
        self.save_node(&node).await?;
        Ok(Reply::Node(Box::new(node)))
    }

    /// Check the key in the same transaction as the change it protects, so
    /// that nothing slips in after a removal.
    async fn node_of(&mut self, proof: &Proof) -> Result<Node, Error> {
        let Some(body) = self.rows.get(Kind::Node, &proof.node).await? else {
            return Err(Refusal::Key.into());
        };
        let mut node: Node = read(&body)?;
        let mut changed = false;
        if node.key == proof.key {
            if node.revoked_at.is_some() {
                return Err(Refusal::Revoked.into());
            }
            // The machine has its new key, so the old one is of no use to it.
            changed = node.previous.take().is_some();
        } else if !matches!(&node.previous, Some(old) if old.key == proof.key && self.now < old.until)
        {
            return Err(Refusal::Key.into());
        }
        if changed || self.now.saturating_sub(node.seen_at) >= SEEN {
            node.seen_at = self.now;
            self.save_node(&node).await?;
        }
        Ok(node)
    }

    async fn rotate(&mut self, by: &Proof, key: &Digest) -> Result<Reply, Error> {
        let mut node = self.node_of(by).await?;
        if !key.valid() {
            return Err(Refusal::Invalid.into());
        }
        // The same key again means that the first answer got lost. Beyond that,
        // a key that was replaced may finish work but not choose its successor.
        if node.key != *key {
            if node.key != by.key {
                return Err(Refusal::Key.into());
            }
            node.previous = Some(Previous {
                key: std::mem::replace(&mut node.key, key.clone()),
                until: self.now.saturating_add(self.policy.key_grace),
            });
            node.rotate = false;
            self.save_node(&node).await?;
        }
        Ok(Reply::Done)
    }

    // Jobs, from the host's side.

    fn compatible(&self, node: &Node, job: &str) -> Result<(), Refusal> {
        if node.local {
            return Ok(());
        }
        let version = node.facts.get("version").ok_or(Refusal::Untested)?;
        let mut peer = self.policy.tested.versions().clone();
        peer.helper = version.parse().map_err(|_| Refusal::Untested)?;
        self.policy
            .tested
            .assign(&peer, &node.id, job)
            .map(|_| ())
            .map_err(|_| Refusal::Untested)
    }

    async fn assign(&mut self, work: &NewJob) -> Result<Reply, Error> {
        named(&work.id)?;
        labelled(&work.needs)?;
        if write(&work.payload)?.len() > BODY {
            return Err(Refusal::Invalid.into());
        }
        if let Some(body) = self.rows.get(Kind::Job, &work.id).await? {
            let job: Job = read(&body)?;
            return if job.work == *work {
                Ok(Reply::Job(Box::new(job)))
            } else {
                Err(Refusal::ReusedId.into())
            };
        }
        // A second life would start again at epoch 1 and receipt 1, which old
        // holders and the host have seen before.
        if self.rows.get(Kind::Gone, &work.id).await?.is_some() {
            return Err(Refusal::ReusedId.into());
        }
        if let Some(node) = &work.node {
            self.fits(node, &work.id).await?;
        }
        let mut job = Job {
            work: work.clone(),
            target: None,
            stranded: false,
            phase: Phase::Queued,
            epoch: 0,
            lease_until: 0,
            assigned_at: self.now,
            stop_at: None,
            runs: Default::default(),
            acts: Default::default(),
            result: None,
            late: Vec::new(),
            decided: 0,
            receipts: 0,
        };
        self.note(&mut job, 0, Event::Assigned).await?;
        self.save(&job).await?;
        Ok(Reply::Job(Box::new(job)))
    }

    /// Whether a job may name this node as the only one.
    async fn fits(&mut self, node: &str, job: &str) -> Result<(), Error> {
        let node = self.node(node).await?;
        if node.revoked_at.is_some() {
            return Err(Refusal::Revoked.into());
        }
        Ok(self.compatible(&node, job)?)
    }

    async fn reassign(&mut self, id: &str, node: Option<&str>) -> Result<Reply, Error> {
        let mut job = self.job(id).await?;
        let waits = matches!(job.phase, Phase::Queued | Phase::Unknown) && job.stop_at.is_none();
        if !waits {
            return Err(Refusal::State.into());
        }
        if let Some(node) = node {
            self.fits(node, id).await?;
        }
        if job.stranded || job.only() != node {
            job.stranded = false;
            job.target = Some(node.map_or(Target::Any, |node| Target::Node(node.into())));
            let epoch = job.epoch;
            let node = node.map(str::to_owned);
            self.note(&mut job, epoch, Event::Reassigned { node })
                .await?;
            self.save(&job).await?;
        }
        Ok(Reply::Job(Box::new(job)))
    }

    async fn stop(&mut self, id: &str) -> Result<Reply, Error> {
        let mut job = self.job(id).await?;
        // An earlier holder can still be at work after another one finished.
        let left =
            matches!(job.phase, Phase::Succeeded | Phase::Failed) && job.loose().next().is_some();
        if (!job.phase.settled() || left) && job.stop_at.is_none() {
            job.stop_at = Some(self.now);
            let epoch = job.epoch;
            self.note(&mut job, epoch, Event::StopAsked).await?;
            self.stopped(&mut job).await?;
            self.save(&job).await?;
        }
        Ok(Reply::Job(Box::new(job)))
    }

    /// A stop is complete when every run that was ever handed out has ended,
    /// also the ones that lost the job earlier.
    async fn stopped(&mut self, job: &mut Job) -> Result<(), Error> {
        if job.stop_at.is_some() && !job.phase.settled() && job.loose().next().is_none() {
            job.phase = Phase::Stopped;
            let epoch = job.epoch;
            self.note(job, epoch, Event::Stopped).await?;
        }
        Ok(())
    }

    async fn decide(&mut self, id: &str, decision: &Decision) -> Result<Reply, Error> {
        let mut job = self.job(id).await?;
        let allowed = match decision {
            // Nobody holds it now, so a decision cannot race with its result.
            Decision::Retry => job.phase == Phase::Unknown && job.stop_at.is_none(),
            Decision::Done { .. } | Decision::Ended => job.phase == Phase::Unknown,
            Decision::Abandon => job.open(),
        };
        // Stale runs can keep a stop open after the job went back to the queue.
        let allowed = allowed
            || (*decision == Decision::Ended
                && (job.phase == Phase::Queued || job.phase.settled())
                && job.stopping());
        // Otherwise it answers only the workers that asked for a person.
        let asked = !allowed
            && *decision == Decision::Ended
            && job.loose().any(|(_, run)| run.unconfirmed.is_some());
        if !allowed && !asked {
            return Err(Refusal::State.into());
        }
        let epoch = job.epoch;
        let event = Event::Decided {
            decision: decision.clone(),
        };
        self.note(&mut job, epoch, event).await?;
        match decision {
            Decision::Retry => {
                job.phase = Phase::Queued;
                job.decided = job.epoch;
                job.acts.clear();
            }
            Decision::Done { result } => {
                job.phase = Phase::Succeeded;
                job.result = Some(result.clone());
            }
            Decision::Ended => {
                let lost = job.phase == Phase::Running && job.unconfirmed();
                for run in job.runs.values_mut() {
                    run.ended |= !asked || run.unconfirmed.is_some();
                }
                if lost {
                    job.phase = Phase::Unknown;
                }
                self.stopped(&mut job).await?;
            }
            // Only the stop is given up. The job has its result already.
            Decision::Abandon if job.phase.settled() => job.stop_at = None,
            Decision::Abandon => job.phase = Phase::Abandoned,
        }
        self.save(&job).await?;
        Ok(Reply::Job(Box::new(job)))
    }

    // Leases.

    async fn lapse(&mut self, job: &mut Job) -> Result<(), Error> {
        let node = holder(job).unwrap_or_default().to_owned();
        job.phase = Phase::Unknown;
        let epoch = job.epoch;
        self.note(job, epoch, Event::Lapsed { node }).await
    }

    fn silent(&self, job: &Job) -> bool {
        job.phase == Phase::Running && job.lease_until.saturating_add(self.policy.grace) <= self.now
    }

    async fn sweep(&mut self) -> Result<Reply, Error> {
        for mut job in self.jobs(true).await? {
            if self.silent(&job) {
                self.lapse(&mut job).await?;
                self.save(&job).await?;
            }
        }
        Ok(Reply::Done)
    }

    /// The holder spoke. Give it a full lease, also if it had been given up on
    /// and nobody took over in the meantime.
    async fn renew(&mut self, job: &mut Job, node: &str) -> Result<(), Error> {
        let until = self.now.saturating_add(self.policy.lease);
        let returned = job.phase == Phase::Unknown;
        if returned {
            job.phase = Phase::Running;
            let (epoch, node) = (job.epoch, node.to_owned());
            self.note(job, epoch, Event::Returned { node }).await?;
        }
        // A quarter of the lease is precise enough and saves most writes.
        if returned || job.lease_until.saturating_add(self.policy.lease / 4) <= until {
            job.lease_until = until;
            self.save(job).await?;
        }
        Ok(())
    }

    async fn poll(&mut self, by: &Proof, poll: &Poll, first: bool) -> Result<Reply, Error> {
        let mut node = self.node_of(by).await?;
        // Never dispatch on a version cached before a worker upgrade. Missing
        // versions still allow renewals, reports, key rotation and stops.
        if !node.local && node.facts.get("version") != poll.version.as_ref() {
            node.facts.remove("version");
            if let Some(version) = &poll.version
                && named(version).is_ok()
            {
                node.facts.insert("version".into(), version.clone());
            }
            if first {
                self.save_node(&node).await?;
            }
        }
        let mut orders = Orders {
            rotate: node.rotate,
            ..Orders::default()
        };
        for held in &poll.held {
            let mut stop = true;
            match self.job(&held.job).await {
                Ok(mut job) => {
                    if holds(&job, held.epoch, &node.id) {
                        stop = job.stop_at.is_some();
                        if first {
                            self.renew(&mut job, &node.id).await?;
                        }
                    }
                    let run = job.runs.get_mut(&held.epoch);
                    if let Some(run) = run.filter(|run| run.node == node.id) {
                        if run.ended {
                            if held.unconfirmed.is_some() {
                                orders.ended.push((held.job.clone(), held.epoch));
                            }
                        } else if first && run.unconfirmed != held.unconfirmed {
                            run.unconfirmed.clone_from(&held.unconfirmed);
                            self.save(&job).await?;
                        }
                    }
                }
                Err(Error::Refused(Refusal::NoSuchJob)) => {}
                Err(error) => return Err(error),
            }
            if stop && !held.ending {
                orders.stops.push((held.job.clone(), held.epoch));
            }
        }
        let mut room = poll.room;
        for mut job in self.jobs(true).await? {
            if self.silent(&job) {
                self.lapse(&mut job).await?;
                self.save(&job).await?;
            }
            if job.stop_at.is_some() {
                orders.stops.extend(unnamed(&job, &node.id, poll));
                continue;
            }
            if room == 0 || self.compatible(&node, &job.work.id).is_err() {
                continue;
            }
            if self.unheard(&job, &node.id, poll, first) {
                // The answer with this offer never arrived. Send the same again,
                // with a new lease so that nobody else gets it meanwhile.
                self.renew(&mut job, &node.id).await?;
                orders.offers.push(offer(&job));
                room -= 1;
            } else if node.open() && self.free(&job, &node) {
                self.claim(&mut job, &node.id).await?;
                orders.offers.push(offer(&job));
                room -= 1;
            }
        }
        Ok(Reply::Orders(orders))
    }

    fn unheard(&self, job: &Job, node: &str, poll: &Poll, first: bool) -> bool {
        let known = |held: &Held| held.job == job.work.id && held.epoch == job.epoch;
        first
            && holds(job, job.epoch, node)
            // Unless the owner has sent it elsewhere since.
            && job.only().is_none_or(|only| only == node)
            && !poll.held.iter().any(known)
            && job.runs[&job.epoch].reports == 0
            && job.acts.values().all(|act| act.epoch != job.epoch)
    }

    fn free(&self, job: &Job, node: &Node) -> bool {
        let waiting = match job.phase {
            Phase::Queued => true,
            Phase::Unknown => job.repeatable(self.policy),
            _ => false,
        };
        let has = |(name, value): (&String, &String)| node.labels.get(name) == Some(value);
        waiting && job.only().is_none_or(|only| only == node.id) && job.work.needs.iter().all(has)
    }

    async fn claim(&mut self, job: &mut Job, node: &str) -> Result<(), Error> {
        job.epoch += 1;
        job.phase = Phase::Running;
        job.lease_until = self.now.saturating_add(self.policy.lease);
        job.runs.insert(
            job.epoch,
            Run {
                node: node.into(),
                claimed_at: self.now,
                reports: 0,
                ended: false,
                unconfirmed: None,
            },
        );
        let (epoch, node) = (job.epoch, node.to_owned());
        self.note(job, epoch, Event::Claimed { node }).await?;
        self.save(job).await
    }

    // What workers say.

    async fn begin(
        &mut self,
        by: &Proof,
        id: &str,
        epoch: u64,
        name: &str,
        attempt: &str,
    ) -> Result<Reply, Error> {
        let node = self.node_of(by).await?;
        named(name)?;
        named(attempt)?;
        let mut job = self.job(id).await?;
        if !holds(&job, epoch, &node.id) {
            return Err(Refusal::Stale.into());
        }
        if job.stop_at.is_some() {
            return Err(Refusal::Stopping.into());
        }
        if let Some(act) = job.acts.get(name) {
            let same = act.epoch == epoch && act.attempt == attempt;
            if same && act.state == ActState::Begun {
                return Ok(Reply::Done);
            }
            if same || act.state != ActState::NotDone {
                return Err(Refusal::ActedBefore.into());
            }
        }
        let state = ActState::Begun;
        let act = Act {
            epoch,
            attempt: attempt.into(),
            state,
        };
        job.acts.insert(name.into(), act);
        let name = name.to_owned();
        self.note(&mut job, epoch, Event::Act { name, state })
            .await?;
        self.save(&job).await?;
        Ok(Reply::Done)
    }

    async fn report(&mut self, node: &Node, report: &Report) -> Result<Ack, Error> {
        let epoch = report.epoch;
        let mut job = match self.job(&report.job).await {
            Ok(job) => job,
            Err(Error::Refused(Refusal::NoSuchJob)) => return Ok(Ack::Stale),
            Err(error) => return Err(error),
        };
        let current = holds(&job, epoch, &node.id);
        let Some(run) = job.runs.get_mut(&epoch).filter(|run| run.node == node.id) else {
            return Ok(Ack::Stale);
        };
        if report.n <= run.reports {
            return Ok(Ack::Repeated);
        }
        run.reports = report.n;
        run.ended |= report.body.last();
        let who = node.id.clone();
        match &report.body {
            Body::Progress(body) => {
                if current {
                    let body = body.clone();
                    self.note(&mut job, epoch, Event::Progress { node: who, body })
                        .await?;
                }
            }
            // True whoever holds the job now. It decides whether to repeat.
            Body::Act { name, done } => {
                let state = if *done {
                    ActState::Done
                } else {
                    ActState::NotDone
                };
                if let Some(act) = job.acts.get_mut(name).filter(|act| act.epoch == epoch) {
                    act.state = state;
                    let name = name.clone();
                    self.note(&mut job, epoch, Event::Act { name, state })
                        .await?;
                }
            }
            Body::Finished { ok, result } => {
                let (ok, result) = (*ok, result.clone());
                // An earlier holder may still be at work, so this result must
                // not close a stop that somebody asked for.
                let open = job.stop_at.is_some() && job.loose().next().is_some();
                if current && !open {
                    job.phase = if ok { Phase::Succeeded } else { Phase::Failed };
                    job.result = Some(result.clone());
                    let event = Event::Finished {
                        node: who,
                        ok,
                        result,
                    };
                    self.note(&mut job, epoch, event).await?;
                } else {
                    let late = Late {
                        node: who.clone(),
                        epoch,
                        at: self.now,
                        ok,
                        result: result.clone(),
                    };
                    if current {
                        job.phase = Phase::Unknown;
                    }
                    if job.late.len() < LATE {
                        job.late.push(late);
                    }
                    let event = Event::Late {
                        node: who,
                        ok,
                        result,
                    };
                    self.note(&mut job, epoch, event).await?;
                }
            }
            Body::Terminated { exit } => {
                let (node, exit) = (who, exit.clone());
                let event = if job.stop_at.is_some() || !current {
                    if current {
                        job.phase = Phase::Unknown;
                    }
                    Event::RunEnded { node, exit }
                } else if job.repeatable(self.policy) {
                    job.phase = Phase::Queued;
                    Event::Requeued { node, exit }
                } else {
                    job.phase = Phase::Unknown;
                    Event::Interrupted { node, exit }
                };
                self.note(&mut job, epoch, event).await?;
            }
        }
        self.stopped(&mut job).await?;
        self.save(&job).await?;
        Ok(if current { Ack::Committed } else { Ack::Stale })
    }
}

fn holder(job: &Job) -> Option<&str> {
    job.runs.get(&job.epoch).map(|run| run.node.as_str())
}

/// Runs of a stopping job that the worker did not name. The offer may never have
/// arrived, but this poll may also be an old one that comes late. So the worker
/// is asked, and only its own report ends the run.
fn unnamed(job: &Job, node: &str, poll: &Poll) -> Vec<(String, u64)> {
    let named = |epoch| {
        let mut held = poll.held.iter();
        held.any(|held| held.job == job.work.id && held.epoch == epoch)
    };
    job.loose()
        .filter(|(epoch, run)| run.node == node && run.reports == 0 && !named(*epoch))
        .filter(|(epoch, _)| job.acts.values().all(|act| act.epoch != *epoch))
        .map(|(epoch, _)| (job.work.id.clone(), epoch))
        .collect()
}

/// Whether this run may still speak for the job: it has the latest number, it
/// has not ended, and nobody decided anything since.
fn holds(job: &Job, epoch: u64, node: &str) -> bool {
    epoch == job.epoch
        && matches!(job.phase, Phase::Running | Phase::Unknown)
        && job
            .runs
            .get(&epoch)
            .is_some_and(|run| run.node == node && !run.ended)
}

fn offer(job: &Job) -> Offer {
    Offer {
        job: job.work.id.clone(),
        epoch: job.epoch,
        payload: job.work.payload.clone(),
    }
}
