// SPDX-License-Identifier: MIT
//! Change a running service, prove it recovered, and roll back when it did
//! not. This module orders the steps and keeps the record. The host performs
//! every action and decides every permission. See
//! `workflows/service-change/README.md` for the files and outcomes.
//!
//! ```
//! use psyche_method::service_change::{Plan, Request, Run, WORKFLOW, revision};
//!
//! let config = include_str!("../workflows/service-change/config.sample.yaml");
//! // A host keeps this digest from its review. It never derives it at run time.
//! let reviewed = revision(WORKFLOW, config);
//! let plan = Plan::pin(WORKFLOW, config, reviewed)?;
//! let run = Run::new(plan, Request {
//!     id: "run-1".into(),
//!     requested_by: "owner".into(),
//!     reason: "raise the worker count".into(),
//! })?;
//! assert!(run.record().outcome.is_none());
//! assert!(Plan::pin(WORKFLOW, &format!("{config}# edited"), reviewed).is_err());
//! # Ok::<(), psyche_method::service_change::Error>(())
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::Hash;

/// The workflow shipped with this release.
pub const WORKFLOW: &str = include_str!("../workflows/service-change/workflow.yaml");

const EVIDENCE: [&str; 3] = ["record.json", "health-before.json", "health-after.json"];

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid YAML: {0}")]
    Yaml(#[from] serde_norway::Error),
    #[error("invalid run record: {0}")]
    Record(#[from] serde_json::Error),
    #[error("invalid {0}")]
    Invalid(&'static str),
    #[error("the workflow or config differs from the reviewed revision")]
    Unreviewed,
    /// The run is unfinished. Resume it from the last saved record.
    #[error("could not save the run record: {0}")]
    Save(#[source] io::Error),
}
use Error::Invalid;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Change,
    Rollback,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Write,
    Restart,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub id: String,
    pub action: Action,
    pub target: String,
    pub cost: u64,
}

/// A service and the one health check that decides whether it is up.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Service {
    pub name: String,
    pub check: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Workflow {
    name: String,
    version: u32,
    tools: BTreeSet<String>,
    approvals: BTreeSet<String>,
    evidence: BTreeSet<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub service: Service,
    pub dependencies: Vec<Service>,
    pub writes: BTreeSet<String>,
    /// Names only. The host's adapters resolve the values.
    pub secrets: BTreeSet<String>,
    pub spend_limit: u64,
    pub thresholds: Thresholds,
    pub change: Vec<Step>,
    pub rollback: Vec<Step>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Thresholds {
    pub recover_within_ms: u64,
    pub poll_every_ms: u64,
    pub check_timeout_ms: u64,
}

/// Digest of the two exact texts a person reviewed together.
pub fn revision(workflow: &str, config: &str) -> Hash {
    let mut hash = Sha256::new();
    for text in [workflow, config] {
        hash.update((text.len() as u64).to_be_bytes());
        hash.update(text);
    }
    hash.finalize().into()
}

/// One reviewed revision, owned by the run. Later edits cannot reach it.
#[derive(Debug)]
pub struct Plan {
    workflow: Workflow,
    config: Config,
    pinned: PinnedText,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PinnedText {
    pub revision: Hash,
    pub workflow: String,
    pub config: String,
}

impl Plan {
    /// `reviewed` comes from the host's review record, never from the files.
    pub fn pin(workflow: &str, config: &str, reviewed: Hash) -> Result<Self, Error> {
        if revision(workflow, config) != reviewed {
            return Err(Error::Unreviewed);
        }
        let plan = Self {
            workflow: serde_norway::from_str(workflow)?,
            config: serde_norway::from_str(config)?,
            pinned: PinnedText {
                revision: reviewed,
                workflow: workflow.into(),
                config: config.into(),
            },
        };
        plan.workflow.check()?;
        plan.config.check(&plan.workflow.tools)?;
        Ok(plan)
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn version(&self) -> u32 {
        self.workflow.version
    }

    fn needs_approval(&self, phase: Phase, action: Action) -> bool {
        self.workflow.approvals.contains(point(phase, action))
    }

    /// The same checks, in the same order, every time.
    fn services(&self) -> impl Iterator<Item = &Service> {
        std::iter::once(&self.config.service).chain(&self.config.dependencies)
    }
}

fn point(phase: Phase, action: Action) -> &'static str {
    match (phase, action) {
        (Phase::Change, Action::Write) => "change.write",
        (Phase::Change, Action::Restart) => "change.restart",
        (Phase::Rollback, Action::Write) => "rollback.write",
        (Phase::Rollback, Action::Restart) => "rollback.restart",
    }
}

fn tool(action: Action) -> &'static str {
    match action {
        Action::Write => "service.write",
        Action::Restart => "service.restart",
    }
}

/// The name format the operations-health check accepts.
fn named(s: &str) -> bool {
    s.len() <= 64
        && s.starts_with(|c: char| c.is_ascii_alphanumeric())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn total(steps: &[Step]) -> Option<u64> {
    steps
        .iter()
        .try_fold(0u64, |sum, s| sum.checked_add(s.cost))
}

impl Workflow {
    fn check(&self) -> Result<(), Error> {
        let points = [Phase::Change, Phase::Rollback]
            .map(|p| [Action::Write, Action::Restart].map(|a| point(p, a)));
        if self.name != "service-change" || self.version == 0 {
            return Err(Invalid("workflow name or version"));
        }
        if !self.tools.contains("health.check")
            || self.tools.iter().any(|t| {
                !["health.check", tool(Action::Write), tool(Action::Restart)].contains(&&**t)
            })
        {
            return Err(Invalid("workflow tools"));
        }
        if self
            .approvals
            .iter()
            .any(|a| !points.as_flattened().contains(&&**a))
        {
            return Err(Invalid("approval point"));
        }
        if !self.evidence.iter().eq(BTreeSet::from(EVIDENCE)) {
            return Err(Invalid("expected evidence"));
        }
        Ok(())
    }
}

impl Config {
    fn check(&self, tools: &BTreeSet<String>) -> Result<(), Error> {
        let services: Vec<_> = std::iter::once(&self.service)
            .chain(&self.dependencies)
            .collect();
        let known: BTreeSet<_> = services.iter().map(|s| &s.name).collect();
        if known.len() != services.len()
            || services.iter().any(|s| !named(&s.name) || !named(&s.check))
        {
            return Err(Invalid("service or dependency"));
        }
        if self.writes.iter().any(|w| !named(w)) {
            return Err(Invalid("write target"));
        }
        if self.secrets.iter().any(|s| !named(s)) {
            return Err(Invalid("secret name"));
        }
        let t = &self.thresholds;
        if t.poll_every_ms == 0 || t.check_timeout_ms == 0 || t.recover_within_ms <= t.poll_every_ms
        {
            return Err(Invalid("thresholds"));
        }
        let mut ids = BTreeSet::new();
        for step in self.change.iter().chain(&self.rollback) {
            let declared = match step.action {
                Action::Write => self.writes.contains(&step.target),
                Action::Restart => known.contains(&step.target),
            };
            if !named(&step.id) || !ids.insert(&step.id) {
                return Err(Invalid("step id"));
            }
            if !declared || !tools.contains(tool(step.action)) {
                return Err(Invalid("undeclared step target or tool"));
            }
        }
        // A step the rollback does not undo could never be restored.
        let touched = |steps: &[Step]| -> BTreeSet<_> {
            steps.iter().map(|s| (s.action, s.target.clone())).collect()
        };
        let change = touched(&self.change);
        if change.is_empty()
            || change != touched(&self.rollback)
            || change.len() != self.change.len()
            || change.len() != self.rollback.len()
        {
            return Err(Invalid("rollback plan"));
        }
        total(&self.change)
            .zip(total(&self.rollback))
            .and_then(|(change, rollback)| change.checked_add(rollback))
            .filter(|&cost| cost <= self.spend_limit)
            .ok_or(Invalid("spending limit"))?;
        Ok(())
    }
}

/// Who asked for the change and why. Each restart records both.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub id: String,
    pub requested_by: String,
    pub reason: String,
}

/// What the host reads from the real target, relative to the current phase:
/// the reviewed change, or the baseline during a rollback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Observed {
    InPlace,
    NotInPlace,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Authorization {
    Granted { by: String },
    Denied { reason: String },
}

pub struct Probe {
    pub healthy: bool,
    pub detail: String,
}

/// One step as the host sees it. `baseline` names the state to restore.
pub struct Task<'a> {
    pub run: &'a Request,
    pub phase: Phase,
    pub step: &'a Step,
    pub baseline: &'a str,
}

/// The host's adapters. Calls block. Redact secrets from returned text.
pub trait Host {
    /// Current time as RFC 3339 with an offset.
    fn now(&mut self) -> String;
    /// Capture what a rollback restores and return its identity. Change nothing.
    fn baseline(&mut self, config: &Config) -> Result<String, String>;
    /// Run one named check and answer within `timeout`.
    fn check(&mut self, service: &Service, timeout: Duration) -> Probe;
    /// Read the target itself. Never answer from what `apply` returned.
    fn observe(&mut self, task: &Task<'_>) -> Observed;
    /// Read the permissions in force now. `needs_approval` marks a step that
    /// also requires a person's answer.
    fn authorize(&mut self, task: &Task<'_>, needs_approval: bool) -> Authorization;
    /// Bring the target to the phase's state. A repeat must be harmless.
    fn apply(&mut self, task: &Task<'_>) -> Result<(), String>;
    /// Store the record durably before returning.
    fn save(&mut self, record: &Record) -> io::Result<()>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// Saved before the action. Still present only if the run was interrupted.
    Started,
    Applied,
    AlreadyInPlace,
    /// Refused before the action ran.
    Blocked,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Attempt {
    pub phase: Phase,
    pub step: Step,
    pub at: String,
    pub requested_by: String,
    pub reason: String,
    pub authorized_by: Option<String>,
    pub state: State,
    pub detail: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Checked {
    pub service: String,
    pub check: String,
    pub healthy: bool,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Health {
    pub taken_at: String,
    pub checks: Vec<Checked>,
}

impl Health {
    pub fn healthy(&self) -> bool {
        self.checks.iter().all(|c| c.healthy)
    }

    fn unhealthy(&self) -> String {
        let failed = self.checks.iter().filter(|c| !c.healthy);
        failed
            .map(|c| format!("{}/{}: {}", c.service, c.check, c.detail))
            .collect::<Vec<_>>()
            .join("; ")
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Changed,
    /// This run applied nothing.
    Blocked {
        reason: String,
    },
    RolledBack {
        cause: String,
    },
    RollbackBlocked {
        cause: String,
        reason: String,
    },
    RollbackFailed {
        cause: String,
        reason: String,
    },
}

/// Everything a later process or an independent reviewer needs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    pub pinned: PinnedText,
    pub request: Request,
    pub baseline: Option<String>,
    pub before: Option<Health>,
    pub attempts: Vec<Attempt>,
    /// Counted before each action, so an uncertain one still counts.
    pub spent: u64,
    /// The last checks after the change, kept when a rollback follows.
    pub after_change: Option<Health>,
    pub rollback_cause: Option<String>,
    pub after_rollback: Option<Health>,
    pub outcome: Option<Outcome>,
}

#[derive(Debug)]
pub struct Run {
    plan: Plan,
    record: Record,
}

enum Stop {
    Blocked(String),
    Failed(String),
}

impl Run {
    pub fn new(plan: Plan, request: Request) -> Result<Self, Error> {
        if !named(&request.id)
            || request.requested_by.trim().is_empty()
            || request.reason.trim().is_empty()
        {
            return Err(Invalid("request"));
        }
        let record = Record {
            pinned: plan.pinned.clone(),
            request,
            baseline: None,
            before: None,
            attempts: Vec::new(),
            spent: 0,
            after_change: None,
            rollback_cause: None,
            after_rollback: None,
            outcome: None,
        };
        Ok(Self { plan, record })
    }

    /// Continue a saved run on the revision it started with.
    pub fn resume(record: &[u8]) -> Result<Self, Error> {
        let record: Record = serde_json::from_slice(record)?;
        let PinnedText {
            revision,
            workflow,
            config,
        } = &record.pinned;
        Ok(Self {
            plan: Plan::pin(workflow, config, *revision)?,
            record,
        })
    }

    pub fn plan(&self) -> &Plan {
        &self.plan
    }

    pub fn record(&self) -> &Record {
        &self.record
    }

    /// The files named under `evidence`, for the core to verify again. A run
    /// that stopped early lacks the health files it never produced.
    pub fn evidence(&self) -> Result<BTreeMap<&'static str, Vec<u8>>, Error> {
        #[derive(Serialize)]
        struct File<'a> {
            taken_at: &'a str,
            checks: &'a [Checked],
            #[serde(skip_serializing_if = "Option::is_none")]
            rolled_back: Option<bool>,
        }
        let r = &self.record;
        let rolled_back = r.rollback_cause.is_some();
        // Never offer the failed change as the health after its rollback.
        let after = if rolled_back {
            &r.after_rollback
        } else {
            &r.after_change
        };
        let [record, before, last] = EVIDENCE;
        let mut files = BTreeMap::from([(record, serde_json::to_vec_pretty(r)?)]);
        for (name, health, rolled_back) in
            [(before, &r.before, None), (last, after, Some(rolled_back))]
        {
            if let Some(Health { taken_at, checks }) = health {
                let file = File {
                    taken_at,
                    checks,
                    rolled_back,
                };
                files.insert(name, serde_json::to_vec_pretty(&file)?);
            }
        }
        Ok(files)
    }

    /// Run to an outcome. Repeating a finished run does nothing, except that
    /// an incomplete rollback continues. An error leaves the run unfinished.
    pub fn execute(&mut self, host: &mut impl Host) -> Result<Outcome, Error> {
        match &self.record.outcome {
            Some(Outcome::RollbackBlocked { .. } | Outcome::RollbackFailed { .. }) => {
                self.record.outcome = None;
            }
            Some(done) => {
                let done = done.clone();
                // An earlier save of this outcome may have failed.
                self.save(host)?;
                return Ok(done);
            }
            None => {}
        }
        let outcome = self.advance(host)?;
        self.record.outcome = Some(outcome.clone());
        self.save(host)?;
        Ok(outcome)
    }

    fn save(&self, host: &mut impl Host) -> Result<(), Error> {
        host.save(&self.record).map_err(Error::Save)
    }

    fn advance(&mut self, host: &mut impl Host) -> Result<Outcome, Error> {
        if self.record.baseline.is_none()
            && let Err(reason) = self.prepare(host)
        {
            return Ok(Outcome::Blocked { reason });
        }
        self.save(host)?;
        if self.record.rollback_cause.is_none() {
            let cause = match self.steps(host, Phase::Change)? {
                None => {
                    let (health, recovered) = self.recover(host);
                    let cause = format!("no recovery within the limit: {}", health.unhealthy());
                    self.record.after_change = Some(health);
                    if recovered {
                        return Ok(Outcome::Changed);
                    }
                    cause
                }
                Some(Stop::Blocked(reason) | Stop::Failed(reason)) => reason,
            };
            // Started counts: the action may have run before an interruption.
            let touched = self
                .record
                .attempts
                .iter()
                .any(|a| matches!(a.state, State::Started | State::Applied | State::Failed));
            if !touched {
                return Ok(Outcome::Blocked { reason: cause });
            }
            self.record.rollback_cause = Some(cause);
            self.save(host)?;
        }
        self.roll_back(host)
    }

    fn prepare(&mut self, host: &mut impl Host) -> Result<(), String> {
        let limit = Duration::from_millis(self.plan.config.thresholds.check_timeout_ms);
        let before = self.sample(host, None, limit);
        // The service itself may be down: the change may be its repair. A
        // broken dependency would make any recovery impossible to prove.
        let broken = before.checks[1..].iter().find(|c| !c.healthy);
        let broken = broken.map(|c| format!("dependency {} is unhealthy: {}", c.service, c.detail));
        self.record.before = Some(before);
        if let Some(reason) = broken {
            return Err(reason);
        }
        let baseline = host
            .baseline(&self.plan.config)
            .map_err(|e| format!("no baseline to restore: {e}"))?;
        self.record.baseline = Some(baseline);
        Ok(())
    }

    fn roll_back(&mut self, host: &mut impl Host) -> Result<Outcome, Error> {
        let cause = self.record.rollback_cause.clone().unwrap_or_default();
        let stop = self.steps(host, Phase::Rollback)?;
        // Verify even an incomplete rollback, but do not wait for it.
        let (health, recovered) = if stop.is_none() {
            self.recover(host)
        } else {
            let limit = Duration::from_millis(self.plan.config.thresholds.check_timeout_ms);
            (self.sample(host, None, limit), false)
        };
        let unhealthy = health.unhealthy();
        self.record.after_rollback = Some(health);
        Ok(match stop {
            Some(Stop::Blocked(reason)) => Outcome::RollbackBlocked { cause, reason },
            Some(Stop::Failed(reason)) => Outcome::RollbackFailed { cause, reason },
            None if recovered => Outcome::RolledBack { cause },
            None => Outcome::RollbackFailed {
                cause,
                reason: format!("the restored service is unhealthy: {unhealthy}"),
            },
        })
    }

    /// Run the phase's steps in order and stop at the first one not in place.
    fn steps(&mut self, host: &mut impl Host, phase: Phase) -> Result<Option<Stop>, Error> {
        let steps = match phase {
            Phase::Change => &self.plan.config.change,
            Phase::Rollback => &self.plan.config.rollback,
        };
        for step in steps.clone() {
            if let Some(stop) = self.step(host, phase, &step)? {
                return Ok(Some(stop));
            }
        }
        Ok(None)
    }

    fn step(
        &mut self,
        host: &mut impl Host,
        phase: Phase,
        step: &Step,
    ) -> Result<Option<Stop>, Error> {
        let request = self.record.request.clone();
        let baseline = self.record.baseline.clone().unwrap_or_default();
        let task = Task {
            run: &request,
            phase,
            step,
            baseline: &baseline,
        };
        let (requested_by, reason) = match (phase, &self.record.rollback_cause) {
            (Phase::Rollback, Some(cause)) => (format!("run {}", request.id), cause.clone()),
            _ => (request.requested_by.clone(), request.reason.clone()),
        };
        let mut attempt = Attempt {
            phase,
            step: step.clone(),
            at: host.now(),
            requested_by,
            reason,
            authorized_by: None,
            state: State::Started,
            detail: None,
        };
        // Establish the real state first. After an interruption this decides
        // whether the action already ran, instead of running it twice.
        let refused = match host.observe(&task) {
            Observed::InPlace => {
                attempt.state = State::AlreadyInPlace;
                self.record.attempts.push(attempt);
                self.save(host)?;
                return Ok(None);
            }
            Observed::Unknown => Some("its current state cannot be read".to_owned()),
            Observed::NotInPlace if !self.affordable(phase, step) => {
                Some("the spending limit is reached".to_owned())
            }
            Observed::NotInPlace => None,
        };
        if let Some(why) = refused {
            return self.refuse(host, attempt, why).map(Some);
        }

        self.record.spent += step.cost;
        self.record.attempts.push(attempt.clone());
        self.save(host)?;
        // Last thing before the action, so a grant withdrawn earlier counts.
        match host.authorize(&task, self.plan.needs_approval(phase, step.action)) {
            Authorization::Granted { by } => attempt.authorized_by = Some(by),
            Authorization::Denied { reason } => {
                self.record.attempts.pop();
                self.record.spent -= step.cost;
                return self.refuse(host, attempt, reason).map(Some);
            }
        }
        let answer = host.apply(&task);
        // The target decides, not the answer: a lost receipt can hide a
        // success and an accepted request can still have changed nothing.
        let observed = host.observe(&task);
        attempt.detail = answer.err();
        let stop = if observed == Observed::InPlace {
            attempt.state = State::Applied;
            None
        } else {
            attempt.state = State::Failed;
            let detail = attempt.detail.as_deref().unwrap_or("no error reported");
            Some(Stop::Failed(format!(
                "step {} did not take effect: {detail}",
                step.id
            )))
        };
        self.record.attempts.pop();
        self.record.attempts.push(attempt);
        self.save(host)?;
        Ok(stop)
    }

    fn refuse(
        &mut self,
        host: &mut impl Host,
        mut attempt: Attempt,
        why: String,
    ) -> Result<Stop, Error> {
        let reason = format!("step {} was not run: {why}", attempt.step.id);
        attempt.state = State::Blocked;
        attempt.detail = Some(why);
        self.record.attempts.push(attempt);
        self.save(host)?;
        Ok(Stop::Blocked(reason))
    }

    /// Before a change, keep enough to pay for the whole rollback.
    fn affordable(&self, phase: Phase, step: &Step) -> bool {
        let reserve = match phase {
            Phase::Change => total(&self.plan.config.rollback),
            Phase::Rollback => Some(0),
        };
        reserve
            .and_then(|r| r.checked_add(step.cost)?.checked_add(self.record.spent))
            .is_some_and(|cost| cost <= self.plan.config.spend_limit)
    }

    fn recover(&self, host: &mut impl Host) -> (Health, bool) {
        let t = &self.plan.config.thresholds;
        let limit = Duration::from_millis(t.recover_within_ms);
        let started = Instant::now();
        loop {
            let health = self.sample(
                host,
                Some((started, limit)),
                Duration::from_millis(t.check_timeout_ms),
            );
            if health.healthy() {
                return (health, true);
            }
            let left = limit.saturating_sub(started.elapsed());
            thread::sleep(left.min(Duration::from_millis(t.poll_every_ms)));
            if started.elapsed() >= limit {
                return (health, false);
            }
        }
    }

    /// Every declared check once. An answer after the window never counts.
    fn sample(
        &self,
        host: &mut impl Host,
        window: Option<(Instant, Duration)>,
        timeout: Duration,
    ) -> Health {
        let left = || window.map(|(start, limit)| limit.saturating_sub(start.elapsed()));
        let taken_at = host.now();
        let checks = self.plan.services().map(|service| {
            let timeout = left().map_or(timeout, |left| left.min(timeout));
            let mut probe = Probe {
                healthy: false,
                detail: "not checked before the recovery limit".into(),
            };
            if !timeout.is_zero() {
                let asked = Instant::now();
                probe = host.check(service, timeout);
                if probe.healthy && asked.elapsed() > timeout {
                    probe.healthy = false;
                    probe.detail = format!("answered after the time limit: {}", probe.detail);
                }
            }
            Checked {
                service: service.name.clone(),
                check: service.check.clone(),
                healthy: probe.healthy,
                detail: probe.detail,
            }
        });
        let checks = checks.collect();
        Health { taken_at, checks }
    }
}
