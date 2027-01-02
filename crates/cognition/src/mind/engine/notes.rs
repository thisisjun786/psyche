// SPDX-License-Identifier: AGPL-3.0-only
//! Only ranges still present in the request suppress recall. The host replaces
//! the snapshot on replay, withdrawal or compaction.
mod opening;
mod person;
mod personal;
pub use personal::{Personal, Recurring};
mod request;
#[cfg(test)]
mod tests;

use super::{
    Engine,
    corrected::corrected,
    follow::{NoteBudget, in_shadow},
    link::Pairs,
    moment, record,
};
use crate::mind::{
    claim::{Claim, Kind, Moment, Quote, Ref, number},
    idle::idle,
    ports::{Embed, EmbeddingSpace, Judge, Mark, Use, View},
    recall::{
        Limits, Path, Query, RankAudit, Status, Withdrawals, gathers_period, or_spare, recall,
        until,
    },
};
use crate::moirai::Correction;
use psys_outlets::{
    BoxFuture, Cancel, Owner,
    commit::{RecordReader, Unsure},
    outlets::{
        Answer, Cx, Ended, EndedIn, Heard, HeardIn, Look, Note, Opening, OpeningIn, Outlet, Plug,
        PlugError, Seen, Shortening, ShorteningIn, SourceRef,
    },
    past::Past,
};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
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
    /// Questions that the shadow index answered in place of the main one.
    pub shadow_searches: usize,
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

/// What no note may quote: a source that the seat withdrew, or a line whose text
/// was deleted from the conversation after the view read it.
struct Seat<'a> {
    records: &'a dyn RecordReader,
    past: &'a dyn Past,
    owner: &'a Owner,
    /// Whether a check met a deleted line. The next follow takes it out of the view.
    deleted: AtomicBool,
}

impl Withdrawals for Seat<'_> {
    fn fallen<'a>(
        &'a self,
        refs: &'a [SourceRef],
    ) -> BoxFuture<'a, Result<Vec<SourceRef>, Unsure>> {
        Box::pin(async move {
            let mut fallen = RecordReader::fallen(self.records, refs).await?;
            let gone = self.past.gone(self.owner, refs).await?;
            self.deleted.fetch_or(!gone.is_empty(), Ordering::Relaxed);
            for source in gone {
                if !fallen.contains(&source) {
                    fallen.push(source);
                }
            }
            Ok(fallen)
        })
    }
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

    /// What one message of a running conversation adds at most, unless the host
    /// chooses. Every note stays in the conversation, so its size counts again on
    /// each request.
    pub const HEARD_CHARS: usize = 6_000;

    /// Bound what one message of a running conversation adds, in place of
    /// [`Self::HEARD_CHARS`]. An opening keeps its own size, and a direct search is
    /// not affected.
    pub fn with_heard_chars(mut self, chars: usize) -> Self {
        self.heard_chars = chars.min(Heard::MAX_CHARS);
        self
    }

    /// Select whole opening entries: impressions of the person, then what
    /// changed since the last conversation. The character budget includes
    /// serialized provenance ranges and cannot raise the cap.
    pub async fn opening(
        &self,
        input: &OpeningIn,
        cx: &Cx,
        max_chars: usize,
    ) -> Result<Vec<Note>, PlugError> {
        self.notes(
            Request::Opening(input),
            cx,
            max_chars.min(Self::OPENING_CHARS).min(self.recall_chars),
            vec![],
            &[],
        )
        .await
    }

    /// An opening begins with what is known about the person, in a few lines.
    async fn live_notes(
        &self,
        input: Request<'_>,
        cx: &Cx,
        limit: usize,
    ) -> Result<Vec<Note>, PlugError> {
        let limit = limit.min(self.recall_chars);
        let Request::Opening(opening) = input else {
            return self.remembered(input, cx, limit).await;
        };
        let start = crate::mind::now();
        let left = cx.deadline.0.saturating_sub(cx.now.0);
        let by = start + Duration::from_millis(left.min(Opening::LIMIT_MS));
        // The memories bring the view up to date, and the card then reads it.
        let room = match self.may_card(&opening.owner).await {
            true => person::CHARS.min(limit / 4),
            false => 0,
        };
        let mut notes = self.remembered(input, cx, limit - room).await?;
        if room > 0
            && let Some(Ok(Some(card))) = until(by, self.card(&opening.owner, cx, room)).await
        {
            notes.insert(0, card);
        }
        Ok(notes)
    }

    // The two note formats share one outlet, time limit and character budget.
    // Select editable facts first so a long search result cannot hide their IDs.
    async fn remembered(
        &self,
        input: Request<'_>,
        cx: &Cx,
        limit: usize,
    ) -> Result<Vec<Note>, PlugError> {
        // A greeting or a command asks for nothing. Corrections still arrive.
        let idle = matches!(input, Request::Heard(i)
            if idle(&i.words, &[i.owner.agent(), i.owner.person(), self.person_label(&i.owner)]));
        let Some(facts) = &self.short_facts else {
            if idle {
                return Ok(vec![]);
            }
            return self.notes(input, cx, limit, vec![], &[]).await;
        };
        let (owner, session, words) = match input {
            Request::Opening(i) => (&i.owner, &i.session, None),
            Request::Heard(i) => (&i.owner, &i.session, Some(i.words.as_str())),
        };
        let Some(mut delivery) = facts
            .prepare(owner, session, words, cx, Some(limit))
            .await?
        else {
            return Ok(vec![]);
        };
        let used = delivery.notes.chars();
        if used < limit && !idle {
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
                .notes(input, cx, limit - used, covered, &delivery.corrections)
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
        corrections: &[Correction],
    ) -> Result<Vec<Note>, PlugError> {
        if stopped(cx) {
            return Ok(vec![]);
        }
        let (owner, session, limit) = match input {
            Request::Opening(i) => (&i.owner, &i.session, Opening::LIMIT_MS),
            Request::Heard(i) => (&i.owner, &i.session, Heard::LIMIT_MS),
        };
        let limit = Duration::from_millis(limit.min(cx.deadline.0.saturating_sub(cx.now.0)));
        let start = crate::mind::now();
        let deadline = start + limit;
        // The question goes first. Stored text it leaves no time for is
        // embedded by the background follower.
        let question_by = start + limit / 3;
        let embed_by = match self
            .embedding_space(owner)
            .await
            .map_err(|e| PlugError(e.0))?
        {
            EmbeddingSpace::Compatible => Some(question_by),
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
        let question = match input {
            Request::Heard(i) => {
                let main = self.embed.as_ref().filter(|_| embed_by.is_some());
                self.question(owner, &i.words, cx, question_by, main).await
            }
            Request::Opening(_) => Question::default(),
        };
        let key = (owner.clone(), session.clone());
        let given = self.sessions.snapshot(&key);
        let taken: Vec<_> = (covered.iter())
            .filter(|q| {
                let (start, end) = (q.start as usize, q.end as usize);
                (corrections.iter()).any(|(old, _)| old.covers(&q.line.id, start, end))
            })
            .cloned()
            .collect();
        let visible = if covered.is_empty() {
            given.as_slice()
        } else {
            covered.extend_from_slice(&given);
            &covered
        };
        let seat = Seat {
            records: self.seat.as_ref(),
            past: self.past.as_ref(),
            owner,
            deleted: AtomicBool::new(false),
        };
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
            let mut contested = None;
            let mut ranks = vec![];
            let habits = self.usage.as_ref().map(|ledger| ledger.habits(owner));
            let result = async {
                let answer = match input {
                    Request::Opening(_) => {
                        let corrected = self.corrected_claims(owner, corrections).await?;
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
                        // Filter before anything can take part in a comparison
                        // or consume the budget.
                        let mut rows = self
                            .offered(self.view.clone())
                            .recallable_at(owner, &ids, None)
                            .await
                            .map_err(|e| PlugError(e.0))?;
                        let names = [owner.agent(), owner.person(), self.person_label(owner)];
                        rows.retain(|row| !row.looked_up() && !row.misattributed(owner, names));
                        // A comparison with a statement left out is no dispute here.
                        let mut pairs = pairs.clone();
                        let ids: HashSet<_> = rows.iter().map(|r| r.seq).collect();
                        pairs.0.retain(|(a, b)| ids.contains(a) && ids.contains(b));
                        // Both user edits and background comparisons can
                        // supersede an observation underlying an interpretation.
                        let replaced = rows
                            .iter()
                            .filter(|row| {
                                row.replaced_by.is_some()
                                    && !matches!(row.claim.kind, Kind::Reading | Kind::Page)
                            })
                            .map(|row| record(row.seq))
                            .chain(corrected)
                            .collect();
                        let invalid = crate::mind::edit::dependents(prefix, replaced);
                        rows.retain(|r| !invalid.contains(&record(r.seq)));
                        pairs.mark(&mut rows);
                        let earlier: HashSet<_> = pairs.0.iter().map(|(a, _)| *a).collect();
                        rows.retain(|r| !earlier.contains(&r.seq));
                        // An impression nobody used for long waits for a question.
                        if let Some(habits) = &habits {
                            rows.retain(|r| {
                                r.claim.kind != Kind::Reading || !habits.archived.contains(&r.seq)
                            });
                        }
                        let candidates = opening::candidates(
                            (owner.agent(), [owner.person(), self.person_label(owner)]),
                            last,
                            &rows,
                            prefix,
                        )?;
                        let words = self
                            .words(owner, &runs, &opening::cited(&candidates))
                            .await
                            .map_err(|e| PlugError(e.0))?;
                        let selection = opening::select(candidates, &words, visible, chars)?;
                        self.remember(owner, ledger);
                        selection
                    }
                    Request::Heard(i) => {
                        let mut query = Query::new(owner, &i.words, moment(cx.now));
                        query.utc_offset_min = cx.utc_offset_min;
                        query.vector = &question.vector;
                        query.floor = question.floor;
                        query.given = visible;
                        query.corrected = &taken;
                        query.once = true;
                        query.person_label = self.person_label(owner);
                        query.usage = habits.as_ref().map(|habits| &habits.usage);
                        query.chars = chars;
                        let period = gathers_period(&i.words, query.now, query.utc_offset_min);
                        let names = [owner.agent(), owner.person(), query.person_label];
                        query.limits = self.recall_limits.live(&i.words, &names, period);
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
                        let invalid = self.corrected_claims(owner, corrections).await?;
                        let view = self
                            .combined(pairs.clone(), invalid)
                            .map_err(|e| PlugError(e.0))?;
                        let view = self.offered(if question.shadow {
                            in_shadow(view)
                        } else {
                            view
                        });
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
                        && (seat.deleted.load(Ordering::Relaxed)
                            || !self
                                .seat
                                .fallen_since(mark.withdrawal, 1)
                                .await
                                .map_err(|e| PlugError(e.0))?
                                .is_empty()) => {}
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
        corrections: &[Correction],
    ) -> Result<HashSet<SourceRef>, PlugError> {
        if corrections.is_empty() {
            return Ok(HashSet::new());
        }
        let lines: HashSet<_> = corrections.iter().map(|(old, _)| &old.line).collect();
        let ledger = self.ledger(owner).await.map_err(|e| PlugError(e.0))?;
        let mut claims = Vec::new();
        for row in &ledger.rows {
            if row.proposal.kind != super::kind::CLAIM
                || !row.proposal.made_from.iter().any(|r| lines.contains(&r.id))
            {
                continue;
            }
            let claim: Claim = serde_json::from_str(&row.proposal.body.0)
                .map_err(|_| PlugError("invalid claim".into()))?;
            claims.push((row.seq, claim));
        }
        let quoted: HashSet<_> = claims
            .iter()
            .flat_map(|(_, claim)| &claim.evidence)
            .map(|quote| &quote.line)
            .filter(|line| lines.contains(&line.id))
            .cloned()
            .collect();
        let quoted: Vec<_> = quoted.into_iter().collect();
        let originals: HashMap<_, _> = if quoted.is_empty() {
            HashMap::new()
        } else {
            let said = self.view.lines(owner, &quoted, 0).await;
            let said = said.map_err(|e| PlugError(e.0))?;
            said.into_iter().map(|l| (l.source, l.text)).collect()
        };
        let mut invalid = HashSet::new();
        for (seq, claim) in claims {
            let falls = |change: &Correction| {
                let quote = claim.evidence.iter().find(|q| q.line.id == change.0.line);
                let text = quote.and_then(|q| originals.get(&q.line));
                corrected(&claim, change, text.map(String::as_str))
            };
            if corrections.iter().any(falls) {
                invalid.insert(record(seq));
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
        // The person can withdraw a rule while its words are being selected.
        if note.from.iter().any(|source| retired.contains(source)) || self.withdrew(&note.from) {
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
        let ids: Vec<u64> = note.from.iter().filter_map(|r| number(&r.id)).collect();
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

    /// The vector of a question, from the main model or else from the shadow's.
    /// Both are asked at once. A main model that fails or is late then costs
    /// the search by meaning nothing but the better ranking.
    async fn question(
        &self,
        owner: &Owner,
        words: &str,
        cx: &Cx,
        by: Instant,
        main: Option<&Arc<dyn Embed>>,
    ) -> Question {
        let words = [words.to_owned()];
        let main = async {
            let embed = main?;
            let answer = until(by, asked(embed, &words, &cx.cancel)).await;
            let late = answer.is_none();
            let vector = answer.flatten();
            if vector.is_none() {
                self.count(|counts| {
                    let count = if late {
                        &mut counts.embed_late
                    } else {
                        &mut counts.embed_failed
                    };
                    *count = count.saturating_add(1);
                });
            }
            vector
        };
        let spare = async {
            let embed = self.shadow.as_ref()?;
            let answer = async {
                // A shadow that cannot be used leaves the other paths.
                let ready = self.shadow_ready(owner).await.unwrap_or(false);
                if ready {
                    asked(embed, &words, &cx.cancel).await
                } else {
                    None
                }
            };
            until(by, answer).await.flatten()
        };
        match or_spare(main, spare).await {
            Ok(vector) => Question {
                vector,
                floor: self.embed.as_ref().and_then(|embed| embed.floor()),
                shadow: false,
            },
            Err(Some(vector)) => {
                self.count(|counts| {
                    counts.shadow_searches = counts.shadow_searches.saturating_add(1);
                });
                Question {
                    vector,
                    floor: self.shadow.as_ref().and_then(|embed| embed.floor()),
                    shadow: true,
                }
            }
            Err(None) => Question::default(),
        }
    }

    fn count(&self, add: impl FnOnce(&mut PathCounts)) {
        add(&mut self
            .sessions
            .counts
            .lock()
            .unwrap_or_else(PoisonError::into_inner));
    }
}

/// A question as a vector, and the index that it belongs to. Empty without one.
#[derive(Default)]
struct Question {
    vector: Vec<f32>,
    floor: Option<f32>,
    shadow: bool,
}

/// `None` unless the model gave one usable vector.
async fn asked(embed: &Arc<dyn Embed>, words: &[String], cancel: &Cancel) -> Option<Vec<f32>> {
    let vectors = embed.embed(words, Use::Asked, cancel).await.ok()?;
    let [vector] = <[_; 1]>::try_from(vectors).ok()?;
    super::material::fits(embed, &vector).then_some(vector)
}

#[derive(Clone, Copy)]
enum Request<'a> {
    Opening(&'a OpeningIn),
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
        Box::pin(self.live_notes(Request::Opening(input), cx, Self::OPENING_CHARS))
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
            let request = Request::Opening(&input);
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
