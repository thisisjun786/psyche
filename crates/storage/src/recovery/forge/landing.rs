// SPDX-License-Identifier: AGPL-3.0-only
//! Merge finished work once the checks of that very commit passed.
//!
//! [`Host`] is what a code host has to offer. [`GitHub`](super::github::GitHub)
//! implements it, and [`Branches`] does for a plain Git server. [`land`] makes
//! a regular merge commit and has no other way to merge. It is an outside act,
//! so the core decides first whether it may happen.
#[cfg(unix)]
use super::sync::{Checkout, PushError, SyncError};
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckState {
    /// Queued, running or waiting for someone.
    Pending,
    /// Passed, or skipped on purpose.
    Passed,
    Failed,
}

/// One result of one check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckRun {
    pub name: String,
    /// The service that reports it. Two services can use the same name.
    pub source: String,
    /// The commit it looked at.
    pub commit: String,
    /// Later runs of a check have a higher number.
    pub order: u64,
    pub state: CheckState,
}

/// Which checks have to pass.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Required {
    /// These names. One that has not reported yet is pending.
    Named(BTreeSet<String>),
    /// Everything that reports, and at least one.
    Everything,
    /// The project has no checks.
    Nothing,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    Passed,
    /// Wait. Holds the names that are missing or not done.
    Pending(BTreeSet<String>),
    Failed(BTreeSet<String>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Evaluation {
    pub verdict: Verdict,
    /// Checks that only looked at another commit. They count for nothing.
    pub stale: BTreeSet<String>,
}

/// Judge `head` by the newest run of each check on that commit alone.
#[must_use]
pub fn evaluate(head: &str, required: &Required, runs: &[CheckRun]) -> Evaluation {
    let mut newest: BTreeMap<(&str, &str), &CheckRun> = BTreeMap::new();
    for run in runs.iter().filter(|run| run.commit == head) {
        let known = newest.entry((&run.name, &run.source)).or_insert(run);
        if run.order >= known.order {
            *known = run;
        }
    }
    let seen: BTreeSet<_> = newest.keys().map(|(name, _)| *name).collect();
    let stale = runs
        .iter()
        .map(|run| run.name.as_str())
        .filter(|name| !seen.contains(name))
        .map(Into::into)
        .collect();
    let counts = |name: &str| match required {
        Required::Named(names) => names.contains(name),
        Required::Everything => true,
        Required::Nothing => false,
    };
    let (mut pending, mut failed) = (BTreeSet::new(), BTreeSet::new());
    for ((name, _), run) in newest.iter().filter(|((name, _), _)| counts(name)) {
        match run.state {
            CheckState::Passed => {}
            CheckState::Pending => drop(pending.insert((*name).to_owned())),
            CheckState::Failed => drop(failed.insert((*name).to_owned())),
        }
    }
    match required {
        Required::Named(names) => {
            pending.extend(names.iter().filter(|n| !seen.contains(n.as_str())).cloned());
        }
        Required::Everything if seen.is_empty() => {
            pending.insert("any check".into());
        }
        _ => {}
    }
    let verdict = if !failed.is_empty() {
        Verdict::Failed(failed)
    } else if !pending.is_empty() {
        Verdict::Pending(pending)
    } else {
        Verdict::Passed
    };
    Evaluation { verdict, stale }
}

/// Work that asks to be merged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Proposal {
    pub head: String,
    pub base_branch: String,
    /// The commit `base_branch` is on.
    pub base: String,
    pub state: ProposalState,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProposalState {
    Open,
    Closed,
    /// With the commit that merged it.
    Merged(String),
}

#[derive(Debug, thiserror::Error)]
pub enum HostError {
    /// The host answered, and nothing changed.
    #[error("the code host refused: {0}")]
    Refused(String),
    /// No answer, or one that does not tell what happened.
    #[error("the code host gave no clear answer: {0}")]
    Unclear(String),
}

/// A place that holds proposals, runs or knows their checks and merges them.
pub trait Host: Sync {
    /// Read the proposal as it is now.
    fn proposal(&self, id: &str) -> impl Future<Output = Result<Proposal, HostError>> + Send;

    /// Every run it knows for this commit. It may include others.
    fn checks(&self, head: &str) -> impl Future<Output = Result<Vec<CheckRun>, HostError>> + Send;

    /// Make a regular merge commit and return it, but only if the proposal is
    /// still at `head`. Report [`HostError::Refused`] only if nothing changed.
    fn merge(&self, id: &str, head: &str)
    -> impl Future<Output = Result<String, HostError>> + Send;
}

/// Proof of a merge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Landed {
    pub id: String,
    /// The commit whose checks passed.
    pub head: String,
    pub base_branch: String,
    /// `git revert -m 1` of this commit undoes the merge.
    pub merge_commit: String,
    /// It had been merged before this call.
    pub already: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum NotLanded {
    #[error("the work is now at {now}, not at the reviewed commit")]
    Moved { now: String },
    #[error("still waiting for {}", list(.0))]
    Pending(BTreeSet<String>),
    #[error("failed: {}", list(.0))]
    Failed(BTreeSet<String>),
    #[error("the proposal was closed")]
    Closed,
    /// Nothing was merged.
    #[error(transparent)]
    Before(HostError),
    /// It may have been merged. Calling [`land`] again finds out first.
    #[error("it is unknown whether the merge happened: {0}")]
    Unknown(String),
}

fn list(names: &BTreeSet<String>) -> String {
    names.iter().cloned().collect::<Vec<_>>().join(", ")
}

/// Merge the proposal `id` if it is still at `reviewed` and that commit passed
/// its checks. Repeating a call never merges twice.
///
/// # Errors
/// Every error but [`NotLanded::Unknown`] means that this call merged nothing.
pub async fn land(
    host: &impl Host,
    id: &str,
    reviewed: &str,
    required: &Required,
) -> Result<Landed, NotLanded> {
    let landed = |proposal: Proposal, merge_commit: String, already| Landed {
        id: id.into(),
        head: proposal.head,
        base_branch: proposal.base_branch,
        merge_commit,
        already,
    };
    let proposal = host.proposal(id).await.map_err(NotLanded::Before)?;
    if proposal.head != reviewed {
        return Err(NotLanded::Moved { now: proposal.head });
    }
    match &proposal.state {
        ProposalState::Open => {}
        ProposalState::Closed => return Err(NotLanded::Closed),
        ProposalState::Merged(commit) => {
            let commit = commit.clone();
            return Ok(landed(proposal, commit, true));
        }
    }
    let runs = host.checks(reviewed).await.map_err(NotLanded::Before)?;
    match evaluate(reviewed, required, &runs).verdict {
        Verdict::Passed => {}
        Verdict::Pending(names) => return Err(NotLanded::Pending(names)),
        Verdict::Failed(names) => return Err(NotLanded::Failed(names)),
    }
    match host.merge(id, reviewed).await {
        Ok(commit) => Ok(landed(proposal, commit, false)),
        Err(refused @ HostError::Refused(_)) => Err(NotLanded::Before(refused)),
        // The answer was lost, not necessarily the merge.
        Err(HostError::Unclear(why)) => match host.proposal(id).await {
            Ok(now) => match now.state.clone() {
                ProposalState::Merged(commit) if now.head == reviewed => {
                    Ok(landed(now, commit, false))
                }
                _ => Err(NotLanded::Unknown(why)),
            },
            Err(_) => Err(NotLanded::Unknown(why)),
        },
    }
}

/// Merges branches on any Git server. The ID of a proposal is its branch. The
/// product supplies the results of its own checks.
#[cfg(unix)]
pub struct Branches<F> {
    pub checkout: Checkout,
    pub base: String,
    /// All runs known for a commit.
    pub runs: F,
}

#[cfg(unix)]
impl<F> Branches<F> {
    async fn git<T: Send + 'static>(
        &self,
        act: impl FnOnce(&Checkout, &str) -> Result<T, HostError> + Send + 'static,
    ) -> Result<T, HostError> {
        let (checkout, base) = (self.checkout.clone(), self.base.clone());
        tokio::task::spawn_blocking(move || act(&checkout, &base))
            .await
            .map_err(|error| HostError::Unclear(error.to_string()))?
    }
}

#[cfg(unix)]
fn refused(error: SyncError) -> HostError {
    HostError::Refused(error.to_string())
}

#[cfg(unix)]
impl<F: Fn(&str) -> Vec<CheckRun> + Send + Sync> Host for Branches<F> {
    async fn proposal(&self, id: &str) -> Result<Proposal, HostError> {
        let id = id.to_owned();
        self.git(move |checkout, base_branch| {
            let head = checkout.fetch(&id).map_err(refused)?;
            let base = checkout.fetch(base_branch).map_err(refused)?;
            let state = match checkout.merge_of(&head, &base).map_err(refused)? {
                Some(commit) => ProposalState::Merged(commit),
                None => ProposalState::Open,
            };
            Ok(Proposal {
                head,
                base_branch: base_branch.into(),
                base,
                state,
            })
        })
        .await
    }

    async fn checks(&self, head: &str) -> Result<Vec<CheckRun>, HostError> {
        Ok((self.runs)(head))
    }

    async fn merge(&self, id: &str, head: &str) -> Result<String, HostError> {
        let (id, head) = (id.to_owned(), head.to_owned());
        self.git(move |checkout, base_branch| {
            if checkout.fetch(&id).map_err(refused)? != head {
                return Err(HostError::Refused("the branch moved".into()));
            }
            let base = checkout.fetch(base_branch).map_err(refused)?;
            // Another attempt can have merged it since the proposal was read.
            if let Some(merged) = checkout.merge_of(&head, &base).map_err(refused)? {
                return Ok(merged);
            }
            let message = format!("Merge branch '{id}' into {base_branch}");
            let commit = checkout
                .merge_commit(&base, &head, &message)
                .map_err(refused)?;
            match checkout.push_commit(&commit, base_branch, Some(&base)) {
                Ok(pushed) => Ok(pushed.commit),
                Err(PushError::Unknown(why)) => Err(HostError::Unclear(why)),
                Err(error) => Err(HostError::Refused(error.to_string())),
            }
        })
        .await
    }
}
