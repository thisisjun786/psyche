// SPDX-License-Identifier: AGPL-3.0-only
//! Only ranges still present in the request suppress recall. The host replaces
//! the snapshot on replay, withdrawal or compaction.
mod opening;
mod personal;
pub use personal::Personal;
mod request;
#[cfg(test)]
mod tests;

use super::{Engine, follow::NoteBudget, link::Pairs, moment, record};
use crate::mind::{
    claim::{Claim, Kind, Moment, Quote, Ref},
    ports::{EmbeddingSpace, Judge, Mark, Use, View},
    recall::{Limits, Path, Query, RankAudit, Status, Withdrawals, recall, until},
};
use psys_outlets::{
    BoxFuture, Owner,
    commit::{RecordReader, Unsure},
    outlets::{
        Answer, Cx, Ended, EndedIn, Heard, HeardIn, Look, Note, Opening, OpeningIn, Outlet, Plug,
        PlugError, Seen, Shortening, ShorteningIn, SourceRef,
    },
};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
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
}

type Visible = HashMap<(Owner, String), Arc<Vec<Quote>>>;

#[derive(Default)]
pub(super) struct Sessions {
    visible: Mutex<Visible>,
    counts: Mutex<PathCounts>,
}

fn stopped(cx: &Cx) -> bool {
    cx.now >= cx.deadline || cx.cancel.is_cancelled()
}

// A dyn RecordReader cannot be directly coerced to an unrelated trait object.
struct Seat<'a>(&'a dyn RecordReader);

impl Withdrawals for Seat<'_> {
    fn fallen<'a>(
        &'a self,
        refs: &'a [SourceRef],
    ) -> BoxFuture<'a, Result<Vec<SourceRef>, Unsure>> {
        RecordReader::fallen(self.0, refs)
    }
}

// Delivery suppresses only verbatim repetition. A correction also
// invalidates paraphrases and every interpretation built on them.
fn corrected(claim: &Claim, replaced: &[(String, usize, usize)]) -> bool {
    claim.evidence.iter().any(|q| {
        replaced.iter().any(|(line, start, end)| {
            q.line.id == *line && (q.start as usize) < *end && *start < q.end as usize
        })
    })
}

impl Engine {
    /// The most that an opening takes. It is sent before anyone asks, so it
    /// stays smaller than an answer to a question.
    pub const OPENING_CHARS: usize = 16_000;

    /// Bound every note of this engine, in Unicode scalars, and divide the
    /// space of a recall. A host with a small context can go below the default
    /// of [`Heard::MAX_CHARS`] (about 8,000 tokens). Nothing can go above it.
    pub fn with_recall_limits(mut self, chars: usize, limits: Limits) -> Self {
        self.recall_chars = chars.min(Heard::MAX_CHARS);
        self.recall_limits = limits;
        self
    }

    /// Bound what one message of a running conversation adds. An opening keeps
    /// its own size, and a direct search is not affected.
    pub fn with_heard_chars(mut self, chars: usize) -> Self {
        self.heard_chars = chars.min(Heard::MAX_CHARS);
        self
    }

    /// Select whole opening entries, always claims first. The character
    /// budget includes serialized provenance ranges and cannot raise the cap.
    pub async fn opening(
        &self,
        input: &OpeningIn,
        cx: &Cx,
        max_chars: usize,
    ) -> Result<Vec<Note>, PlugError> {
        self.opening_at(input, cx, max_chars, moment(cx.now)).await
    }

    /// Select memories at a historical instant, including before 1970.
    /// The host clock in `cx` still controls the time budget.
    pub async fn opening_at(
        &self,
        input: &OpeningIn,
        cx: &Cx,
        max_chars: usize,
        as_of: Moment,
    ) -> Result<Vec<Note>, PlugError> {
        self.notes(
            Request::Opening(input, as_of),
            cx,
            max_chars.min(Self::OPENING_CHARS).min(self.recall_chars),
            vec![],
            &[],
        )
        .await
    }

    // The two note formats share one outlet, time limit and character budget.
    // Select editable facts first so a long search result cannot hide their IDs.
    async fn live_notes(
        &self,
        input: Request<'_>,
        cx: &Cx,
        limit: usize,
    ) -> Result<Vec<Note>, PlugError> {
        let limit = limit.min(self.recall_chars);
        let Some(facts) = &self.short_facts else {
            return self.notes(input, cx, limit, vec![], &[]).await;
        };
        let (owner, session, words) = match input {
            Request::Opening(i, _) => (&i.owner, &i.session, None),
            Request::Heard(i) => (&i.owner, &i.session, Some(i.words.as_str())),
        };
        let Some(mut delivery) = facts
            .prepare(owner, session, words, cx, Some(limit))
            .await?
        else {
            return Ok(vec![]);
        };
        let used = delivery.notes.chars();
        if used < limit {
            let mut covered = Vec::new();
            for (source, start, end) in delivery.covered.drain(..) {
                covered.push(Quote {
                    line: Ref::from(&source),
                    start: u32::try_from(start)
                        .map_err(|_| PlugError("invalid fact start".into()))?,
                    end: u32::try_from(end).map_err(|_| PlugError("invalid fact end".into()))?,
                });
            }
            let notes = self
                .notes(input, cx, limit - used, covered, &delivery.replaced)
                .await?;
            delivery.notes.extend(notes);
        }
        Ok(delivery.publish(cx))
    }

    async fn notes(
        &self,
        input: Request<'_>,
        cx: &Cx,
        chars: usize,
        mut covered: Vec<Quote>,
        replaced: &[(String, usize, usize)],
    ) -> Result<Vec<Note>, PlugError> {
        if stopped(cx) {
            return Ok(vec![]);
        }
        let (owner, session, limit) = match input {
            Request::Opening(i, _) => (&i.owner, &i.session, Opening::LIMIT_MS),
            Request::Heard(i) => (&i.owner, &i.session, Heard::LIMIT_MS),
        };
        let limit = Duration::from_millis(limit.min(cx.deadline.0.saturating_sub(cx.now.0)));
        let start = crate::mind::now();
        let deadline = start + limit;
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
        let vector = match (input, embed_by) {
            (Request::Heard(i), Some(by)) => self.question_vector(&i.words, cx, by).await,
            _ => vec![],
        };
        let key = (owner.clone(), session.clone());
        let given = self.sessions.snapshot(&key);
        let visible = if covered.is_empty() {
            given.as_slice()
        } else {
            covered.extend_from_slice(&given);
            &covered
        };
        let seat = Seat(self.seat.as_ref());
        for attempt in 0..2 {
            let current = self
                .follow_ended(owner, &cx.cancel, Some(NoteBudget { deadline, embed_by }))
                .await
                .map_err(|e| PlugError(e.0))?;
            // A view that could not catch up may still hold words that were
            // edited away. Nothing can be served from it.
            let Some((_, ended)) = current.filter(|_| !stopped(cx)) else {
                return Ok(vec![]);
            };
            // A slow start must not cost the whole note. The view is current,
            // so a short search without a judge still answers. The first cut
            // leaves the host time to receive what was found.
            let grace = limit / 10;
            let aim = deadline.checked_sub(limit / 20).unwrap_or(deadline);
            let hurried = crate::mind::now() + grace > aim;
            let by = aim.max(crate::mind::now() + grace);
            let mark = self.view.mark(owner).await.map_err(|e| PlugError(e.0))?;
            let pairs = self
                .pairs_at(owner, mark)
                .await
                .map_err(|e| PlugError(e.0))?;
            let mut omitted = 0;
            let mut contested = None;
            let mut ranks = vec![];
            let habits = self.usage.as_ref().map(|ledger| ledger.habits(owner));
            let result = async {
                let answer = match input {
                    Request::Opening(_, now) => {
                        let ledger = self.ledger(owner).await.map_err(|e| PlugError(e.0))?;
                        if ledger.withdrawal != mark.withdrawal {
                            self.remember(owner, ledger);
                            return Ok(None);
                        }
                        let shared: std::collections::HashSet<_> = self
                            .view
                            .retired_records(owner)
                            .await
                            .map_err(|e| PlugError(e.0))?
                            .into_iter()
                            .collect();
                        let runs = self.runs(owner, &ended).await.map_err(|e| PlugError(e.0))?;
                        let last = self.last_talk(owner, &runs).await?;
                        // Work from the projected prefix. A later independent
                        // append need not invalidate this selection.
                        let prefix =
                            &ledger.rows[..ledger.rows.partition_point(|r| r.seq <= mark.record)];
                        // A second follower can retire rows without changing the mark.
                        // Preserve the cached ledger and its row offsets.
                        let filtered;
                        let prefix = if shared.is_empty() {
                            prefix
                        } else {
                            filtered = prefix
                                .iter()
                                .filter(|row| !shared.contains(&row.seq))
                                .cloned()
                                .collect::<Vec<_>>();
                            &filtered
                        };
                        let ids: Vec<_> = prefix
                            .iter()
                            .filter(|r| r.proposal.kind == super::kind::CLAIM)
                            .map(|r| r.seq)
                            .collect();
                        // Filter inherited restrictions before standing requests
                        // can participate in comparisons or consume the budget.
                        let scoped = self.workspace.as_ref().map(|s| s.view(self.view.clone()));
                        let view = match &scoped {
                            Some(view) => view.as_ref(),
                            None => self.view.as_ref(),
                        };
                        let mut rows = view
                            .recallable_at(owner, &ids, None)
                            .await
                            .map_err(|e| PlugError(e.0))?;
                        // A comparison waiting elsewhere is not a dispute here.
                        let mut pairs = pairs.clone();
                        if scoped.is_some() {
                            let ids: HashSet<_> = rows.iter().map(|r| r.seq).collect();
                            pairs.0.retain(|(a, b)| ids.contains(a) && ids.contains(b));
                        }
                        // Both user edits and background comparisons can
                        // supersede an observation underlying an interpretation.
                        let replaced = rows
                            .iter()
                            .filter(|row| {
                                corrected(&row.claim, replaced)
                                    || (row.replaced_by.is_some()
                                        && !matches!(row.claim.kind, Kind::Reading | Kind::Page))
                            })
                            .map(|row| record(row.seq))
                            .collect();
                        let invalid = crate::mind::edit::dependents(prefix, replaced);
                        rows.retain(|r| !invalid.contains(&record(r.seq)));
                        // Keep the person's standing request even while its redrawn
                        // predecessor awaits comparison.
                        pairs.mark(&mut rows);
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
                        // Last, so that a request still retires what it replaced.
                        if let Some(keeps) = &self.host_rules {
                            rows.retain(|r| {
                                !r.claim.always
                                    || !r.claim.evidence.iter().any(|q| keeps(&(&q.line).into()))
                            });
                        }
                        // An impression nobody used for long waits for a question.
                        if let Some(habits) = &habits {
                            rows.retain(|r| {
                                r.claim.always
                                    || r.claim.kind != Kind::Reading
                                    || !habits.archived.contains(&r.seq)
                            });
                        }
                        let candidates = opening::candidates(
                            (owner.agent(), self.person_label(owner)),
                            last,
                            &rows,
                            prefix,
                            now,
                        )?;
                        let words = self
                            .words(owner, &runs, &opening::cited(&candidates))
                            .await
                            .map_err(|e| PlugError(e.0))?;
                        let selection = opening::select(candidates, &words, visible, chars, now)?;
                        self.remember(owner, ledger);
                        omitted = selection.omitted;
                        selection.note
                    }
                    Request::Heard(i) => {
                        let mut query = Query::new(owner, &i.words, moment(cx.now));
                        query.utc_offset_min = cx.utc_offset_min;
                        query.vector = &vector;
                        query.given = visible;
                        query.once = true;
                        query.usage = habits.as_ref().map(|habits| &habits.usage);
                        query.chars = chars;
                        query.limits = self.recall_limits;
                        query.cancel = cx.cancel.clone();
                        query.seat = Some(&seat);
                        let typed = self
                            .live_judge
                            .as_ref()
                            .and_then(|bind| bind(i, cx, mark, query.scope));
                        let judge: Option<&dyn Judge> = match &typed {
                            Some(judge) => Some(judge),
                            None if self.live_judge.is_some() => None,
                            None => self.judge.as_deref(),
                        };
                        query.judge = judge.filter(|_| !hurried);
                        let invalid = self.corrected_claims(owner, replaced).await?;
                        let view = self
                            .combined(pairs.clone(), invalid)
                            .map_err(|e| PlugError(e.0))?;
                        let view: Arc<dyn View> = match &self.workspace {
                            Some(scope) => scope.view(view),
                            None => view,
                        };
                        self.sessions
                            .recall(view.as_ref(), query, by, &mut contested, &mut ranks)
                            .await?
                    }
                };
                let Some((note, delivered)) = answer else {
                    return Ok(Some(vec![]));
                };
                let check_by = deadline.max(crate::mind::now() + grace);
                if self.affected(owner, mark, &pairs, &note, check_by).await? {
                    return Ok(None);
                }
                // The final checks decide what a late note may show, not the
                // clock. A host that stopped waiting drops the answer itself.
                if stopped(cx) {
                    return Ok(Some(vec![]));
                }
                self.sessions
                    .publish(
                        (key.clone(), given.clone()),
                        (note, delivered),
                        (&seat, self.view.as_ref()),
                        cx,
                        deadline,
                    )
                    .await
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
                    if let Some(pair) = contested.filter(|_| !notes.is_empty()) {
                        self.notice(owner, pair);
                    }
                    if let Some(ledger) = &self.usage
                        && !notes.is_empty()
                        && !ranks.is_empty()
                    {
                        ledger.ranked(owner, moment(cx.now), ranks);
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

    /// When the last conversation here ended. What changed since is news.
    async fn last_talk(
        &self,
        owner: &Owner,
        runs: &[super::follow::Run],
    ) -> Result<Option<Moment>, PlugError> {
        let local = match &self.workspace {
            Some(scope) => {
                let lines = runs.iter().flat_map(|run| run.lines.iter());
                let ids = lines.map(|line| line.id.clone()).collect();
                let local = scope.local(owner, ids).await;
                Some(local.map_err(|e| PlugError(e.0))?)
            }
            None => None,
        };
        self.latest(runs, local.as_ref())
            .await
            .map_err(|e| PlugError(e.0))
    }

    // Search hits can be derived from claims that did not themselves rank.
    // Resolve the full dependency chain before hydrating any hit or page.
    async fn corrected_claims(
        &self,
        owner: &Owner,
        replaced: &[(String, usize, usize)],
    ) -> Result<HashSet<SourceRef>, PlugError> {
        if replaced.is_empty() {
            return Ok(HashSet::new());
        }
        let lines: HashSet<_> = replaced.iter().map(|(line, ..)| line).collect();
        let ledger = self.ledger(owner).await.map_err(|e| PlugError(e.0))?;
        let mut invalid = HashSet::new();
        for row in &ledger.rows {
            if row.proposal.kind != super::kind::CLAIM
                || !row.proposal.made_from.iter().any(|r| lines.contains(&r.id))
            {
                continue;
            }
            let claim: Claim = serde_json::from_str(&row.proposal.body.0)
                .map_err(|_| PlugError("invalid claim".into()))?;
            if corrected(&claim, replaced) {
                invalid.insert(record(row.seq));
            }
        }
        let invalid = crate::mind::edit::dependents(&ledger.rows, invalid);
        self.remember(owner, ledger);
        Ok(invalid)
    }

    async fn affected(
        &self,
        owner: &Owner,
        mark: Mark,
        pairs: &Pairs,
        note: &Note,
        deadline: Instant,
    ) -> Result<bool, PlugError> {
        let retired = self.retired(owner).map_err(|e| PlugError(e.0))?;
        if note.from.iter().any(|source| retired.contains(source)) {
            return Ok(true);
        }
        let current = self.view.mark(owner).await.map_err(|e| PlugError(e.0))?;
        // A direct edit can reach the seat before any follower. Inspect
        // only records since selection and retry only for affected evidence.
        let mut after = mark.record;
        loop {
            let page = self
                .seat
                .read(super::NAME, owner, after, 256)
                .await
                .map_err(|e| PlugError(e.0))?;
            for row in &page {
                if row.seq <= after {
                    return Err(PlugError("invalid record stream".into()));
                }
                after = row.seq;
                match row.proposal.kind.as_str() {
                    super::kind::VERDICT
                        if row.proposal.made_from.iter().any(|r| note.from.contains(r)) =>
                    {
                        return Ok(true);
                    }
                    super::kind::CLAIM => {
                        let claim: Claim = serde_json::from_str(&row.proposal.body.0)
                            .map_err(|_| PlugError("invalid claim".into()))?;
                        if claim
                            .replaces
                            .is_some_and(|old| note.from.contains(&SourceRef::from(&old.claim)))
                        {
                            return Ok(true);
                        }
                    }
                    _ => {}
                }
            }
            if page.is_empty() {
                break;
            }
            if crate::mind::now() >= deadline {
                return Ok(true);
            }
        }
        if current == mark {
            return Ok(false);
        }
        if current.withdrawal != mark.withdrawal || current.record < mark.record {
            return Ok(true);
        }
        let ids: Vec<u64> = note
            .from
            .iter()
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

#[derive(Clone, Copy)]
enum Request<'a> {
    Opening(&'a OpeningIn, Moment),
    Heard(&'a HeardIn),
}

impl Plug<Opening> for Engine {
    fn name(&self) -> &str {
        crate::moirai::OPENING
    }

    fn at<'a>(
        &'a self,
        input: &'a OpeningIn,
        cx: &'a Cx,
    ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(self.live_notes(
            Request::Opening(input, moment(cx.now)),
            cx,
            Self::OPENING_CHARS,
        ))
    }
}

/// The request loses its earlier notes at a cut. Choose the lasting memories
/// again, as at an opening but shorter, from what stands now.
impl Plug<Shortening> for Engine {
    fn name(&self) -> &str {
        crate::moirai::SHORTENING
    }

    fn at<'a>(
        &'a self,
        input: &'a ShorteningIn,
        cx: &'a Cx,
    ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(async move {
            self.restore(&input.owner, &input.session, &[]);
            let input = OpeningIn {
                owner: input.owner.clone(),
                session: input.session.clone(),
            };
            let request = Request::Opening(&input, moment(cx.now));
            self.live_notes(request, cx, crate::moirai::KEPT_CHARS)
                .await
        })
    }
}

impl Plug<Heard> for Engine {
    fn name(&self) -> &str {
        crate::moirai::HEARD
    }

    fn at<'a>(
        &'a self,
        input: &'a HeardIn,
        cx: &'a Cx,
    ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(self.live_notes(Request::Heard(input), cx, self.heard_chars))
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
