// SPDX-License-Identifier: LicenseRef-LINA-Module-1.1
//! Draw from a closed conversation, then verify the draft under a separate claim.
//! The host alone owns the conversation, schedules private calls and writes receipts.

use std::{collections::HashSet, sync::Arc};

use psyche_outlets::{
    At, Json, Owner,
    commit::{Commit, Record, Step, StepKey},
    outlets::SourceRef,
    past::{Past, Stretch},
    run::{Urgency, WorkerError},
};

mod drawing;
mod notes;
mod told;
pub use notes::Recall;
pub use told::Remember;

const ENGINE: &str = "moirai";
const VERSION: &str = "1";

async fn history(
    seat: &dyn Commit,
    engine: &str,
    owner: &Owner,
) -> Result<Vec<Record>, WorkerError> {
    let mut after = 0;
    let mut result = Vec::new();
    loop {
        let page = seat
            .read(engine, owner, after, 128)
            .await
            .map_err(|_| WorkerError("memory read uncertain".into()))?;
        if page.is_empty() {
            return Ok(result);
        }
        for row in page {
            if row.seq <= after || row.owner != *owner || row.engine != engine {
                return Err(WorkerError("invalid memory stream".into()));
            }
            after = row.seq;
            result.push(row);
        }
    }
}

async fn records(seat: &dyn Commit, owner: &Owner) -> Result<Vec<Record>, WorkerError> {
    history(seat, ENGINE, owner).await
}

async fn finished(seat: &dyn Commit, owner: &Owner) -> Result<HashSet<StepKey>, WorkerError> {
    let mut done = HashSet::new();
    let mut after = 0;
    loop {
        let page = seat
            .done(ENGINE, owner, after, 128)
            .await
            .map_err(|_| WorkerError("could not read receipts".into()))?;
        if page.is_empty() {
            return Ok(done);
        }
        for (seq, key) in page {
            if seq <= after {
                return Err(WorkerError("invalid receipt order".into()));
            }
            done.insert(key);
            after = seq;
        }
    }
}

/// UTC dates for journal lines. Each complete Gregorian cycle spans 146097 days.
fn day(at: At) -> String {
    let days = at.0 / 86_400_000;
    let mut year = 1970 + days / 146097 * 400;
    let mut left = days % 146097;
    loop {
        let leap =
            year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
        for (index, length) in [
            31,
            if leap { 29 } else { 28 },
            31,
            30,
            31,
            30,
            31,
            31,
            30,
            31,
            30,
            31,
        ]
        .into_iter()
        .enumerate()
        {
            if left < length {
                return format!("{year:04}-{:02}-{:02}", index + 1, left + 1);
            }
            left -= length;
        }
        year += 1;
    }
}

struct Material {
    step: Step,
    at: At,
    recovering: bool,
    draft: Option<Json>,
    stretch: Stretch,
    memories: Vec<Record>,
}

/// A restart reconstructs progress from the host's receipts.
pub struct Moirai {
    seat: Arc<dyn Commit>,
    past: Option<Arc<dyn Past>>,
    model: String,
    effort: String,
    urgency: Urgency,
}

fn key(stage: &str, source: &SourceRef) -> StepKey {
    StepKey(format!(
        "{stage}/{VERSION}/{}/{}",
        source.id, source.revision
    ))
}

impl Moirai {
    pub fn new(seat: Arc<dyn Commit>, model: String, effort: String) -> Self {
        Self {
            past: None,
            seat,
            model,
            effort,
            urgency: Urgency::Work,
        }
    }

    pub fn with_past(mut self, past: Arc<dyn Past>) -> Self {
        self.past = Some(past);
        self
    }

    pub fn at_night(mut self) -> Self {
        self.urgency = Urgency::Idle;
        self
    }

    async fn oldest(
        &self,
        owner: &Owner,
        done: &HashSet<StepKey>,
        memories: Vec<Record>,
    ) -> Result<Option<Material>, WorkerError> {
        let Some(past) = &self.past else {
            return Ok(None);
        };
        let closed = past
            .ended(owner)
            .await
            .map_err(|_| WorkerError("could not list past".into()))?;
        for (source, at) in closed {
            let draw = key("draw", &source);
            let verify = key("verify", &source);
            if done.contains(&verify) {
                continue;
            }
            let (key, draft) = if done.contains(&draw) {
                let Some(p) = memories
                    .iter()
                    .find(|r| r.key == draw && r.proposal.kind == "draft")
                    .map(|r| &r.proposal)
                else {
                    continue;
                };
                (verify, Some(p.body.clone()))
            } else {
                (draw, None)
            };
            let Some(stretch) = past
                .stretch(owner, &source)
                .await
                .map_err(|_| WorkerError("could not read past".into()))?
            else {
                continue;
            };
            if stretch.source != source {
                continue;
            }
            // A withdrawal can hide a whole verified record even when one
            // of its original lines survives in the new revision.
            let recovering = source.revision.checked_sub(1).is_some_and(|revision| {
                let previous = StepKey(format!("verify/{VERSION}/{}/{revision}", source.id));
                done.contains(&previous) && !memories.iter().any(|r| r.key == previous)
            });
            let step = Step {
                engine: ENGINE.into(),
                owner: owner.clone(),
                key,
                basis: vec![source],
                seen: None,
            };
            return Ok(Some(Material {
                step,
                at,
                recovering,
                draft,
                stretch,
                memories,
            }));
        }
        Ok(None)
    }
}

#[cfg(test)]
mod crash;
#[cfg(test)]
mod past_tests;
#[cfg(test)]
mod seat;
#[cfg(test)]
mod tests;
#[cfg(test)]
use tests::{answer, fixture};
