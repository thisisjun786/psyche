// SPDX-License-Identifier: AGPL-3.0-only
//! Draw from a closed conversation, then verify the draft under a separate claim.
//! The host alone owns the conversation, schedules private calls and writes receipts.

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, PoisonError},
};

use psys_outlets::{
    At, Owner,
    commit::{Record, RecordReader, Step, StepKey},
    outlets::SourceRef,
    past::{Line, Past, Stretch, What},
    run::{CallProfile, Urgency, WorkerError},
};

mod drawing;
mod notes;
mod told;
pub(crate) use notes::Correction;
pub(crate) use notes::{HEARD, KEPT_CHARS, OPENING, SHORTENING};
pub use notes::{Recall, require};
pub use told::{FactPlace, Remember};
pub(crate) use told::{Replaced, replaced};

const ENGINE: &str = "moirai";
const VERSION: &str = "1";

async fn history(
    seat: &dyn RecordReader,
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

async fn records(seat: &dyn RecordReader, owner: &Owner) -> Result<Vec<Record>, WorkerError> {
    history(seat, ENGINE, owner).await
}

async fn finished(seat: &dyn RecordReader, owner: &Owner) -> Result<HashSet<StepKey>, WorkerError> {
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
            if told::replaced(&key).is_some() {
                let row = seat
                    .read(ENGINE, owner, seq - 1, 1)
                    .await
                    .map_err(|_| WorkerError("replacement outcome uncertain".into()))?;
                if row
                    .first()
                    .is_some_and(|r| r.seq == seq && r.key == key && r.proposal.kind == "give_up")
                {
                    after = seq;
                    continue;
                }
            }
            done.insert(key);
            after = seq;
        }
    }
}

/// The date where the person was when they wrote the line, or in UTC if nobody
/// recorded that. Each complete Gregorian cycle spans 146097 days.
fn day(at: At, utc_offset_min: Option<i32>) -> String {
    let shift = i64::from(utc_offset_min.unwrap_or_default()) * 60_000;
    let days = at.0.saturating_add_signed(shift) / 86_400_000;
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
    draft: Option<Record>,
    stretch: Stretch,
    memories: Vec<Record>,
    range: Vec<String>,
}

/// A restart reconstructs progress from the host's receipts.
pub struct Moirai {
    seat: Arc<dyn RecordReader>,
    past: Option<Arc<dyn Past>>,
    profile: CallProfile,
    urgency: Urgency,
    // The driver calls shorter and give_up on the same worker. Only the
    // committed proposal owns progress across processes.
    shortened: Mutex<HashMap<Owner, (StepKey, Vec<String>)>>,
}

fn sources(line: &Line) -> impl Iterator<Item = &SourceRef> {
    let from = match &line.what {
        What::Noted { from, .. } => from.as_slice(),
        _ => &[],
    };
    std::iter::once(&line.source).chain(from)
}

fn key(stage: &str, source: &SourceRef) -> StepKey {
    StepKey(format!(
        "{stage}/{VERSION}/{}/{}",
        source.id, source.revision
    ))
}

fn part_key(stage: &str, source: &SourceRef, lines: &[String]) -> StepKey {
    match (lines.first(), lines.last()) {
        (Some(first), Some(last)) => StepKey(format!(
            "{stage}-part/{VERSION}/{}",
            serde_json::json!([source.id, source.revision, first, last])
        )),
        _ => key(stage, source),
    }
}

struct Pending {
    key: StepKey,
    range: Vec<String>,
    draft: Option<Record>,
}

// The draw owns the continuation even if its check rejects every candidate.
fn pending(
    source: &SourceRef,
    done: &HashSet<StepKey>,
    records: &[Record],
) -> Result<Option<Pending>, WorkerError> {
    let mut range = Vec::new();
    loop {
        let draw = part_key("draw", source, &range);
        if !done.contains(&draw) {
            return Ok(Some(Pending {
                key: draw,
                range,
                draft: None,
            }));
        }
        let Some(row) = records.iter().find(|r| r.key == draw) else {
            return Ok(None);
        };
        let verify = part_key("verify", source, &range);
        if row.proposal.kind == "draft" && !done.contains(&verify) {
            return Ok(Some(Pending {
                key: verify,
                range,
                draft: Some(row.clone()),
            }));
        }
        let body: serde_json::Value = serde_json::from_str(&row.proposal.body.0)
            .map_err(|_| WorkerError("invalid draw record".into()))?;
        let Some(unread) = body.get("unread") else {
            return Ok(None);
        };
        let next: Vec<String> = serde_json::from_value(unread.clone())
            .map_err(|_| WorkerError("invalid unread lines".into()))?;
        let mut prior = range.iter();
        if next.is_empty()
            || (!range.is_empty()
                && (next.len() >= range.len() || !next.iter().all(|id| prior.any(|old| old == id))))
        {
            return Err(WorkerError("invalid draw continuation".into()));
        }
        range = next;
    }
}

impl Moirai {
    pub fn new(seat: Arc<dyn RecordReader>, model: String, effort: String) -> Self {
        Self {
            past: None,
            seat,
            profile: CallProfile::new(model, effort),
            urgency: Urgency::Work,
            shortened: Mutex::default(),
        }
    }

    /// Replace the model, thinking and output limit of every draw and check.
    pub fn with_profile(mut self, profile: CallProfile) -> Self {
        self.profile = profile;
        self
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
        let mut unavailable = None;
        for (source, at) in closed {
            let Some(Pending { key, range, draft }) = pending(&source, done, &memories)? else {
                continue;
            };
            let mut stretch = match past.stretch(owner, &source).await {
                Ok(Some(stretch)) => stretch,
                Ok(None) => continue,
                Err(e) => {
                    unavailable.get_or_insert(WorkerError(e.0));
                    continue;
                }
            };
            if stretch.source != source {
                continue;
            }
            // A damaged fork may have lost the only journal copy of a
            // withdrawal. Check the seat before copying even a note or draft.
            let mut batch = vec![source.clone()];
            batch.extend(stretch.lines.iter().flat_map(sources).cloned());
            if let Some(row) = &draft {
                batch.extend_from_slice(&row.proposal.made_from);
            }
            let fallen = self
                .seat
                .fallen(&batch)
                .await
                .map_err(|_| WorkerError("source check unavailable".into()))?;
            let gone: HashSet<_> = fallen.iter().map(|s| s.id.as_str()).collect();
            if gone.contains(source.id.as_str()) {
                continue;
            }
            if draft.as_ref().is_some_and(|row| {
                row.proposal
                    .made_from
                    .iter()
                    .any(|s| gone.contains(s.id.as_str()))
            }) {
                return Err(WorkerError("draft withdrawn during read".into()));
            }
            let mut removed = HashSet::new();
            stretch.lines.retain(|line| {
                if sources(line).any(|s| gone.contains(s.id.as_str())) {
                    removed.insert(line.source.id.clone());
                    return false;
                }
                true
            });
            if !range.is_empty() {
                let remaining: Vec<_> = range.iter().filter(|id| !removed.contains(*id)).collect();
                if !stretch
                    .lines
                    .iter()
                    .take(remaining.len())
                    .map(|l| &l.source.id)
                    .eq(remaining.iter().copied())
                {
                    unavailable.get_or_insert(WorkerError("changed continuation".into()));
                    continue;
                }
                stretch.lines.truncate(remaining.len());
            }
            self.shortened
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .retain(|who, (prior, _)| who != owner || *prior == key);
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
                draft,
                stretch,
                memories,
                range,
            }));
        }
        unavailable.map_or(Ok(None), Err)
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
