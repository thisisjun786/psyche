// SPDX-License-Identifier: AGPL-3.0-only
//! Product-owned upgrade rehearsals. Engines cannot approve their own replacement.
use semver::Version;
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::BTreeSet;

/// Exact builds, including metadata. A compatible product folder alone is
/// insufficient evidence that the three programs have worked together.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Versions {
    pub app: Version,
    pub core: Version,
    pub helper: Version,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Baseline,
    Candidate,
    Interrupt,
    Resume,
    Rollback,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Refusal {
    #[error("provide at least three distinct nonblank work IDs")]
    Workload,
    #[error("replacement rehearsal failed at {0:?}")]
    Rehearsal(Phase),
    #[error("untested app, core and helper combination")]
    Untested,
    #[error("missing authenticated helper or work ID")]
    MissingIdentity,
}

/// Keep only the selected build active for new assignments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tested(Versions);

/// The host stores this with the outstanding job and removes it on settlement.
/// Restore only from trusted host storage, never from a reconnecting peer.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Assignment {
    #[serde(rename = "versions_v1")]
    versions: Versions,
    #[serde(deserialize_with = "identity")]
    helper: String,
    #[serde(deserialize_with = "identity")]
    job: String,
}

fn identity<'de, D: Deserializer<'de>>(input: D) -> Result<String, D::Error> {
    let id = String::deserialize(input)?;
    if id.trim().is_empty() {
        return Err(serde::de::Error::custom(Refusal::MissingIdentity));
    }
    Ok(id)
}

impl Tested {
    /// The app, core and worker built and integration-tested together in this
    /// workspace. A host replacing any of them must use `rehearse` instead.
    #[must_use]
    pub fn bundled() -> Self {
        let core = Version::parse(env!("CARGO_PKG_VERSION")).expect("Cargo package version");
        Self(Versions {
            app: core.clone(),
            helper: core.clone(),
            core,
        })
    }

    /// The host supplies the app and core. Only the worker runs elsewhere.
    #[must_use]
    pub fn versions(&self) -> &Versions {
        &self.0
    }

    /// Run the same ordered workload on isolated copies. Start a fresh copy
    /// for Interrupt, stop after its prefix, then reopen that copy for Resume
    /// and again with the old build for Rollback. Replay from the start each
    /// time. The last job must be performed by the old build on rollback.
    ///
    /// The trusted host returns all durable (work ID, outcome) pairs in order,
    /// including repeats, or None on failure. Never use a live external action.
    pub fn rehearse<T: Eq>(
        previous: Versions,
        candidate: Versions,
        jobs: &[&str],
        mut run: impl FnMut(Phase, &Versions, &[&str]) -> Option<Vec<(String, T)>>,
    ) -> Result<Self, Refusal> {
        if jobs.len() < 3
            || jobs.iter().any(|id| id.trim().is_empty())
            || jobs.iter().collect::<BTreeSet<_>>().len() != jobs.len()
        {
            return Err(Refusal::Workload);
        }
        let baseline = run(Phase::Baseline, &previous, jobs)
            .filter(|rows| {
                rows.iter()
                    .map(|(id, _)| id.as_str())
                    .eq(jobs.iter().copied())
            })
            .ok_or(Refusal::Rehearsal(Phase::Baseline))?;
        for (phase, build, count) in [
            (Phase::Candidate, &candidate, jobs.len()),
            (Phase::Interrupt, &candidate, 1),
            (Phase::Resume, &candidate, jobs.len() - 1),
            (Phase::Rollback, &previous, jobs.len()),
        ] {
            if run(phase, build, &jobs[..count]).as_deref() != Some(&baseline[..count]) {
                return Err(Refusal::Rehearsal(phase));
            }
        }
        Ok(Self(candidate))
    }

    /// Check a new assignment before dispatch. The host authenticates the
    /// helper and owns job uniqueness, permission and the right to stop it.
    pub fn assign(&self, peer: &Versions, helper: &str, job: &str) -> Result<Assignment, Refusal> {
        if peer != &self.0 {
            return Err(Refusal::Untested);
        }
        if helper.trim().is_empty() || job.trim().is_empty() {
            return Err(Refusal::MissingIdentity);
        }
        Ok(Assignment {
            versions: peer.clone(),
            helper: helper.into(),
            job: job.into(),
        })
    }
}

impl Assignment {
    /// A reconnect can report on this job even after a build change.
    /// This check grants no new assignment or right to commit.
    pub fn accepts_report(&self, peer: &Versions, helper: &str, job: &str) -> bool {
        self.versions == *peer && self.helper == helper && self.job == job
    }
}
