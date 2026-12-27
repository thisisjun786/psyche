// SPDX-License-Identifier: MIT
//! Only ranges still present in the request suppress recall. The host replaces
//! the snapshot on replay, withdrawal or compaction.
mod opening;
mod request;
#[cfg(test)]
mod tests;

use super::{Engine, follow::NoteBudget, ledger::Ledger, link::Pairs, moment, record};
use crate::mind::{
    claim::{Quote, Ref},
    ports::{EmbeddingSpace, Mark, Use},
    recall::{Path, Query, Status, Withdrawals, after_opening, until},
};
use psyche_outlets::{
    BoxFuture, Owner,
    commit::{Commit, Unsure},
    outlets::{
        Cx, Ended, EndedIn, Heard, HeardIn, Look, Note, Opening, OpeningIn, Outlet, Plug,
        PlugError, Seen, SourceRef,
    },
};
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

/// Cumulative attempts across clones of this engine. Judge and question
/// embedding failures are reported separately from the four view paths.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PathCounts {
    pub late: usize,
    pub failed: usize,
    pub late_by_path: BTreeMap<Path, usize>,
    pub failed_by_path: BTreeMap<Path, usize>,
    pub judge_late: usize,
    pub judge_failed: usize,
    pub embed_late: usize,
    pub embed_failed: usize,
    /// Notes served without vectors because the model changed or was unknown.
    pub embedding_mismatch: usize,
    /// Standing requests left out for lack of space across completed openings.
    pub opening_omitted: usize,
    /// Opening calls that reached their engine deadline, included in `note_late`.
    pub opening_late: usize,
    /// Whole Opening or Heard calls that reached their deadline, including
    /// pending futures dropped after it. Independent of individual path delays.
    pub note_late: usize,
}

type Key = (Owner, String);

#[derive(Clone, Default)]
struct Snapshot {
    ranges: Vec<Quote>,
    opening_owed: bool,
}

#[derive(Default)]
pub(super) struct Sessions {
    visible: Mutex<HashMap<Key, Arc<Snapshot>>>,
    counts: Mutex<PathCounts>,
}

fn stopped(cx: &Cx) -> bool {
    cx.now >= cx.deadline || cx.cancel.is_cancelled()
}

// A dyn Commit cannot be directly coerced to an unrelated trait object.
struct Seat<'a>(&'a dyn Commit);

impl Withdrawals for Seat<'_> {
    fn fallen<'a>(
        &'a self,
        refs: &'a [SourceRef],
    ) -> BoxFuture<'a, Result<Vec<SourceRef>, Unsure>> {
        Commit::fallen(self.0, refs)
    }
}

impl Engine {
    /// Select whole opening entries, always claims first. The character
    /// budget includes serialized provenance ranges and cannot raise the cap.
    pub fn opening(
        &self,
        input: &OpeningIn,
        cx: &Cx,
        max_chars: usize,
    ) -> impl Future<Output = Result<Vec<Note>, PlugError>> {
        // Even dropping the future before its first poll must leave a retry.
        let key = (input.owner.clone(), input.session.clone());
        let snapshot = self.sessions.snapshot(&key, true);
        self.notes(
            Request::Opening(input, max_chars.min(Heard::MAX_CHARS), snapshot),
            cx,
        )
    }

    async fn notes(&self, input: Request<'_>, cx: &Cx) -> Result<Vec<Note>, PlugError> {
        let (owner, session, limit) = match &input {
            Request::Opening(i, ..) => (&i.owner, &i.session, Opening::LIMIT_MS),
            Request::Heard(i) => (&i.owner, &i.session, Heard::LIMIT_MS),
        };
        let limit = Duration::from_millis(limit.min(cx.deadline.0.saturating_sub(cx.now.0)));
        let start = crate::mind::now();
        let deadline = start + limit;
        let _timer = request::NoteTimer {
            sessions: &self.sessions,
            deadline,
            opening: matches!(input, Request::Opening(..)),
        };
        if stopped(cx) {
            return Ok(vec![]);
        }
        // The question goes first. Stored text it leaves no time for is
        // embedded by the background follower.
        let embed_by = match self
            .embedding_space(owner)
            .await
            .map_err(|e| PlugError(e.0))?
        {
            EmbeddingSpace::Compatible => Some(start + limit / 3),
            EmbeddingSpace::RebuildRequired => {
                let mut counts = self
                    .sessions
                    .counts
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                counts.embedding_mismatch = counts.embedding_mismatch.saturating_add(1);
                None
            }
        };
        let vector = match (&input, embed_by) {
            (Request::Heard(i), Some(by)) => self.question_vector(&i.words, cx, by).await,
            _ => vec![],
        };
        let key = (owner.clone(), session.clone());
        let given = match &input {
            Request::Opening(_, _, snapshot) => snapshot.clone(),
            Request::Heard(_) => self.sessions.snapshot(&key, false),
        };
        let seat = Seat(self.seat.as_ref());
        for attempt in 0..2 {
            let ended = self.past.ended(owner).await.map_err(|e| PlugError(e.0))?;
            self.follow_ended(
                owner,
                &cx.cancel,
                &ended,
                Some(NoteBudget { deadline, embed_by }),
            )
            .await
            .map_err(|e| PlugError(e.0))?;
            if stopped(cx) || crate::mind::now() >= deadline {
                return Ok(vec![]);
            }
            let mark = self.view.mark(owner).await.map_err(|e| PlugError(e.0))?;
            let pairs = self
                .pairs_at(owner, mark)
                .await
                .map_err(|e| PlugError(e.0))?;
            let mut omitted = 0;
            let result = async {
                let mut answers = Vec::new();
                let mut shown = Vec::new();
                if given.opening_owed {
                    let chars = match input {
                        Request::Opening(_, chars, _) => chars,
                        Request::Heard(_) => Heard::MAX_CHARS,
                    };
                    let mut ledger = Ledger::load(self.seat.as_ref(), owner)
                        .await
                        .map_err(|e| PlugError(e.0))?;
                    if ledger.withdrawal != mark.withdrawal {
                        return Ok(None);
                    }
                    ledger.rows.retain(|row| row.seq <= mark.record);
                    let talks = self.talks(owner).await.map_err(|e| PlugError(e.0))?;
                    let ids: Vec<_> = ledger
                        .rows
                        .iter()
                        .filter(|r| r.proposal.kind == super::kind::CLAIM)
                        .map(|r| r.seq)
                        .collect();
                    let mut rows = self
                        .view
                        .claims(owner, &ids)
                        .await
                        .map_err(|e| PlugError(e.0))?;
                    // Keep the person's standing request even while its redrawn
                    // predecessor awaits comparison.
                    pairs.mark(&mut rows);
                    let now = moment(cx.now);
                    for &(earlier, later) in &pairs.0 {
                        if rows.iter().any(|r| {
                            r.seq == later
                                && r.claim.always
                                && (r.claim.held.to.is_some_and(|end| end <= now)
                                    || r.claim.held.from.is_some_and(|start| start > now))
                        }) {
                            continue;
                        }
                        rows.retain(|r| r.seq != earlier);
                    }
                    if matches!(input, Request::Heard(_)) {
                        rows.retain(|r| r.claim.always);
                    }
                    let selection = opening::select(
                        owner,
                        &talks,
                        &rows,
                        &ledger.rows,
                        &given.ranges,
                        chars,
                        now,
                    )?;
                    omitted = selection.omitted;
                    shown = selection.shown;
                    answers.extend(selection.note);
                }
                if let Request::Heard(i) = input {
                    let mut query = Query::new(owner, &i.words, moment(cx.now));
                    query.utc_offset_min = cx.utc_offset_min;
                    query.vector = &vector;
                    let mut visible;
                    query.given = if let Some((note, ranges)) = answers.first() {
                        query.chars = Heard::MAX_CHARS.saturating_sub(note.text.chars().count());
                        visible = given.ranges.clone();
                        visible.extend_from_slice(ranges);
                        &visible
                    } else {
                        &given.ranges
                    };
                    query.cancel = cx.cancel.clone();
                    query.seat = Some(&seat);
                    query.judge = self.judge.as_deref();
                    let view = self
                        .combined(owner, pairs.clone())
                        .map_err(|e| PlugError(e.0))?;
                    if query.chars > 0 {
                        answers.extend(
                            self.sessions
                                .recall(view.as_ref(), query, &shown, deadline)
                                .await?,
                        );
                    }
                }
                if answers.is_empty() && !given.opening_owed {
                    return Ok(Some(vec![]));
                }
                if !answers.is_empty() && self.affected(owner, mark, &pairs, &answers).await? {
                    return Ok(None);
                }
                if stopped(cx) || crate::mind::now() >= deadline {
                    return Ok(Some(vec![]));
                }
                self.sessions
                    .publish((key.clone(), given.clone()), answers, &seat, cx, deadline)
                    .await
                    .map(Some)
            }
            .await;
            match result {
                Ok(Some(notes)) => {
                    if omitted > 0 {
                        let mut counts = self
                            .sessions
                            .counts
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner);
                        counts.opening_omitted = counts.opening_omitted.saturating_add(omitted);
                    }
                    return Ok(notes);
                }
                Ok(None) => {}
                Err(_)
                    if attempt == 0
                        && !self
                            .seat
                            .fallen_since(mark.withdrawal, 1)
                            .await
                            .map_err(|e| PlugError(e.0))?
                            .is_empty() => {}
                Err(e) => return Err(e),
            }
            if stopped(cx) || crate::mind::now() >= deadline {
                break;
            }
        }
        Ok(vec![])
    }

    async fn affected(
        &self,
        owner: &Owner,
        mark: Mark,
        pairs: &Pairs,
        answers: &[(Note, Vec<Quote>)],
    ) -> Result<bool, PlugError> {
        let current = self.view.mark(owner).await.map_err(|e| PlugError(e.0))?;
        if current == mark {
            return Ok(false);
        }
        if current.withdrawal != mark.withdrawal || current.record < mark.record {
            return Ok(true);
        }
        let ids: Vec<u64> = answers
            .iter()
            .flat_map(|(note, _)| &note.from)
            .filter_map(|r| r.id.strip_prefix("record:")?.parse().ok())
            .collect();
        if ids.is_empty() {
            return Ok(false);
        }
        let verdicts = self
            .view
            .verdicts(owner, &ids)
            .await
            .map_err(|e| PlugError(e.0))?;
        if verdicts.iter().any(|(seq, _)| *seq > mark.record) {
            return Ok(true);
        }
        let next = self
            .pairs_at(owner, current)
            .await
            .map_err(|e| PlugError(e.0))?;
        Ok(pairs
            .0
            .symmetric_difference(&next.0)
            .any(|(a, b)| ids.contains(a) || ids.contains(b)))
    }

    async fn question_vector(&self, words: &str, cx: &Cx, by: Instant) -> Vec<f32> {
        let Some(embed) = &self.embed else {
            return vec![];
        };
        let words = [words.to_owned()];
        let answer = until(by, embed.embed(&words, Use::Asked, &cx.cancel)).await;
        let late = answer.is_none();
        if let Some(Ok(mut vectors)) = answer
            && vectors.len() == 1
            && let Some(vector) = vectors.pop()
            && !vector.is_empty()
            && vector.len() == embed.dims()
            && vector.iter().all(|n| n.is_finite())
        {
            return vector;
        }
        let mut counts = self
            .sessions
            .counts
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let count = if late {
            &mut counts.embed_late
        } else {
            &mut counts.embed_failed
        };
        *count = count.saturating_add(1);
        vec![]
    }
}

enum Request<'a> {
    Opening(&'a OpeningIn, usize, Arc<Snapshot>),
    Heard(&'a HeardIn),
}

impl Plug<Opening> for Engine {
    fn name(&self) -> &str {
        "moirai.opening"
    }

    fn at<'a>(
        &'a self,
        input: &'a OpeningIn,
        cx: &'a Cx,
    ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(self.opening(input, cx, Heard::MAX_CHARS))
    }
}

impl Plug<Heard> for Engine {
    fn name(&self) -> &str {
        "moirai.heard"
    }

    fn at<'a>(
        &'a self,
        input: &'a HeardIn,
        cx: &'a Cx,
    ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(self.notes(Request::Heard(input), cx))
    }
}

impl Plug<Ended> for Engine {
    fn name(&self) -> &str {
        "moirai.ended"
    }

    fn at<'a>(&'a self, input: &'a EndedIn, cx: &'a Cx) -> BoxFuture<'a, Result<Look, PlugError>> {
        Box::pin(async move {
            Ok(if input.session.is_some() && !stopped(cx) {
                Look::Soon
            } else {
                Look::Nothing
            })
        })
    }
}
