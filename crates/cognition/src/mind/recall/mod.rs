// SPDX-License-Identifier: AGPL-3.0-only
//! Read-only recall for a conversation or a journal search. The caller owns
//! authentication and supplies a question vector from the view's index space.
//! No prompt, generation, or write occurs here.
mod bridge;
mod chain;
mod changes;
mod cited;
mod conformance;
mod cover;
pub mod deadlines;
mod evidence;
mod hints;
mod limits;
mod memory;
pub(in crate::mind) use memory::Interval;
mod origins;
mod pages;
mod parallel;
mod period;
mod rank;
mod render;
mod sequel;
mod spoken;
mod superseded;
#[cfg(test)]
mod tests;
mod typed;
mod usage;
mod window;
pub(super) mod wording;
mod zoom;

pub use cited::{Passage, Support};
pub use typed::{AXES, ClaimAdvice, RecallAdvice, RecallScore, TypedJudge, axes};
pub use usage::{Habits, RankAudit, RankReason, Selection, Usage, UsageLedger};
pub use wording::asked;

pub use conformance::assert_view;
pub use evidence::{Trace, trace};
pub(in crate::mind) use hints::gathers_period;
pub use hints::{Hints, hints};
pub use limits::Limits;
pub use memory::MemoryView;
pub use origins::{Roots, roots};
pub use rank::{Path, Ranked, Ranking, Status};

use super::{
    claim::{Moment, Quote, Ref, number, record},
    idle::idle,
    ports::{Item, Judge, Said, Scope, View},
};
use evidence::Evidence;
pub(super) use parallel::{both, or_spare, until};
use psys_outlets::{
    BoxFuture, Cancel, Owner,
    commit::{RecordReader, Unsure},
    outlets::{Heard, Note, Outlet, SourceRef},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Duration, Instant},
};

pub(super) fn sequence(r: &Ref) -> Option<u64> {
    let seq = number(&r.id)?;
    (record(seq) == *r).then_some(seq)
}

/// A read-only capability for the commit seat's final withdrawal check.
pub trait Withdrawals: Sync {
    fn fallen<'a>(&'a self, refs: &'a [SourceRef])
    -> BoxFuture<'a, Result<Vec<SourceRef>, Unsure>>;
}

impl<T: RecordReader + ?Sized> Withdrawals for T {
    fn fallen<'a>(
        &'a self,
        refs: &'a [SourceRef],
    ) -> BoxFuture<'a, Result<Vec<SourceRef>, Unsure>> {
        RecordReader::fallen(self, refs)
    }
}

pub struct Query<'a> {
    pub owner: &'a Owner,
    pub question: &'a str,
    /// What the host calls the person, if not by their identity.
    pub person_label: &'a str,
    pub now: Moment,
    /// The asker's current minutes east of UTC, independent of recalled speakers.
    pub utc_offset_min: Option<i32>,
    pub scope: Scope,
    pub vector: &'a [f32],
    /// A text less similar to `vector` than this is no match by meaning. Nearest
    /// does not mean near: without it a greeting finds the whole memory.
    pub floor: Option<f32>,
    pub seeds: &'a [Item],
    /// UTF-8 ranges still visible in this request, after compaction.
    pub given: &'a [Quote],
    /// Those of `given` that a correction took back. They are never shown, but
    /// a statement that outlives the correction is still news.
    pub corrected: &'a [Quote],
    /// The conversation keeps every note it got, so tell each thing once.
    /// `given` then also names the records whose statements it shows, and the
    /// rest of a long original returns only for a word the shown part lacks.
    pub once: bool,
    pub judge: Option<&'a dyn Judge>,
    /// Opt into tie breaking and per-hit audit with counts for this owner
    /// and snapshot only. Missing items have zero usage.
    pub usage: Option<&'a BTreeMap<Item, Usage>>,
    /// Supply the commit seat whenever the view can lag withdrawals.
    /// None is for self-contained snapshots such as MemoryView.
    pub seat: Option<&'a dyn Withdrawals>,
    pub per_path: usize,
    /// The whole note, in Unicode scalars. The default is about 8,000 tokens.
    pub chars: usize,
    /// How the note divides that space.
    pub limits: Limits,
    pub timeout: Duration,
    /// Until when the scores of a judge count. [`recall`] sets it for the call,
    /// so that a judge knows what a search has left of `timeout`.
    pub score_by: Option<Instant>,
    pub cancel: Cancel,
}

impl<'a> Query<'a> {
    pub fn new(owner: &'a Owner, question: &'a str, now: Moment) -> Self {
        Self {
            owner,
            question,
            person_label: owner.person(),
            now,
            utc_offset_min: None,
            // An old value may be the only wording in the question. It
            // travels with the successor, never as a standalone current fact.
            scope: Scope {
                replaced: true,
                edition: hints::edition(question),
                ..Scope::default()
            },
            vector: &[],
            floor: None,
            seeds: &[],
            given: &[],
            corrected: &[],
            once: false,
            judge: None,
            usage: None,
            seat: None,
            per_path: 100,
            chars: Heard::MAX_CHARS,
            limits: Limits::default(),
            timeout: Duration::from_millis(Heard::LIMIT_MS),
            score_by: None,
            cancel: Cancel::default(),
        }
    }

    /// Whether the line was said, not printed by a tool, within the period and
    /// cutoff in question. A running conversation is not told of a greeting.
    fn covers(&self, line: &Said) -> bool {
        !line.action()
            && !(self.once && idle(&line.text, &self.names()))
            && self.scope.known_by.is_none_or(|cut| line.at <= cut)
            && self.scope.within.is_none_or(|s| {
                s.from.is_none_or(|t| t <= line.at) && s.to.is_none_or(|t| line.at < t)
            })
    }

    /// What the participants may be called.
    fn names(&self) -> [&'a str; 3] {
        [self.owner.agent(), self.owner.person(), self.person_label]
    }

    async fn check(&self, refs: &[SourceRef]) -> Result<(), Unsure> {
        if self.cancel.is_cancelled() {
            return Err(Unsure("recall cancelled".into()));
        }
        if let Some(seat) = self.seat
            && !seat.fallen(refs).await?.is_empty()
        {
            return Err(Unsure("withdrawn during recall".into()));
        }
        Ok(())
    }
}

#[derive(Debug, PartialEq)]
pub struct Recall {
    pub ranking: Ranking,
    pub note: Option<Note>,
    /// Verbatim source ranges delivered by this note, excluding paraphrases.
    pub delivered: Vec<Quote>,
    /// The two statements in this note, earlier report first, that most look
    /// like two states of one thing and have no verdict yet. A host can have
    /// them compared once, now or later, with `Engine::notice`.
    pub contested: Option<(u64, u64)>,
}

/// A late search or Judge loses only its own votes. If the whole recall is late,
/// the best matches found so far still make a smaller note. Failure to verify
/// evidence aborts delivery. Hosts must also check Note.from on later reuse.
pub async fn recall(view: &dyn View, query: &Query<'_>) -> Result<Recall, Unsure> {
    let view = &spoken::Spoken::new(view, query.once, query.names());
    let start = super::now();
    let budget = query.timeout;
    let deadline = start
        .checked_add(budget)
        .ok_or_else(|| Unsure("deadline out of range".into()))?;
    if query.cancel.is_cancelled() {
        return Err(Unsure("recall cancelled".into()));
    }
    let question = wording::asked(query.question);
    let query = &Query {
        question: &question,
        cancel: query.cancel.clone(),
        ..*query
    };
    // Reserve time for hydration, optional reranking and the final seat check.
    let mut ranking = rank::search(view, query, deadline - budget / 3).await;
    cover::credit(view, query, &mut ranking, deadline - budget / 3).await;
    let links = bridge::follow(view, query, &mut ranking, deadline - budget / 3).await;
    if ranking.hits.is_empty() {
        return Ok(Recall {
            ranking,
            note: None,
            delivered: vec![],
            contested: None,
        });
    }
    // Enough to answer from if the rest of the work runs out of time.
    let secured = Ranking {
        paths: ranking.paths.clone(),
        judge: None,
        hits: (0..)
            .zip(&ranking.hits)
            .filter(|(rank, hit)| {
                *rank < SECURED || links.steps.iter().any(|link| link.item == hit.item)
            })
            .map(|(_, hit)| hit.clone())
            .collect(),
    };
    // Written from inside, so a checked result that is only a moment late
    // survives the deadline.
    let mut full = None;
    until(deadline, async {
        full = Some(assemble(view, query, ranking, links.clone(), deadline).await);
    })
    .await;
    match full {
        Some(Ok(found)) => return Ok(found),
        Some(Err(error)) if super::now() < deadline => return Err(error),
        _ if query.cancel.is_cancelled() => return Err(Unsure("recall cancelled".into())),
        _ => {}
    }
    let by = deadline.max(super::now()) + REDUCED;
    until(by, reduced(view, query, secured, links))
        .await
        .ok_or_else(|| Unsure("recall deadline".into()))?
}

/// Matches kept for a reduced note.
const SECURED: usize = 12;
/// What a reduced note may take beyond the deadline.
const REDUCED: Duration = Duration::from_millis(100);

/// A note from the matches in hand, without a judge, pages or neighbouring
/// conversations. Matches that rest on something withdrawn are left out, and
/// the final check still covers everything that is shown.
async fn reduced(
    view: &dyn View,
    query: &Query<'_>,
    mut ranking: Ranking,
    mut links: chain::Links,
) -> Result<Recall, Unsure> {
    if query.judge.is_some() {
        ranking.judge = Some(Status::Late);
    }
    let mut evidence = Evidence::load(view, query, &ranking).await?;
    let mut gone = BTreeSet::new();
    if let Some(seat) = query.seat {
        let fallen = seat.fallen(&evidence.sources()).await?;
        gone.extend(fallen);
    }
    if !gone.is_empty() {
        ranking.hits.retain(|hit| {
            evidence
                .hit_sources(&hit.item)
                .iter()
                .all(|source| !gone.contains(source))
        });
        // A line of facts with a missing step proves nothing.
        links = chain::Links::default();
        evidence = Evidence::load(view, query, &ranking).await?;
        evidence
            .lines
            .retain(|line, _| !gone.contains(&SourceRef::from(line)));
    }
    evidence.links = links;
    evidence.retire(view, query).await?;
    evidence.exclude(query)?;
    ranking.hits.retain(|r| evidence.text(&r.item).is_some());
    evidence.break_ties(&mut ranking.hits, query, |hit| hit.score);
    finish(query, ranking, evidence, None, &[]).await
}

/// Render the note and check everything it rests on right before delivery.
async fn finish(
    query: &Query<'_>,
    mut ranking: Ranking,
    mut evidence: Evidence,
    page: Option<pages::Excerpt>,
    turns: &[zoom::Turn],
) -> Result<Recall, Unsure> {
    let (note, delivered) = render::select(&mut ranking, &mut evidence, query, page, turns)
        .map_or_else(|| (None, vec![]), |(note, ranges)| (Some(note), ranges));
    // The returned ranking also reports hits that did not fit the note.
    // Check them at delivery without adding them to the note's provenance.
    if query.seat.is_some() {
        let mut refs = evidence.ranked_sources(&ranking);
        if let Some(note) = &note {
            refs.extend_from_slice(&note.from);
        }
        refs.sort_unstable();
        refs.dedup();
        if !refs.is_empty() {
            query.check(&refs).await?;
        }
    }
    if query.cancel.is_cancelled() {
        return Err(Unsure("recall cancelled".into()));
    }
    let contested = note
        .as_ref()
        .and_then(|note| evidence.contested(query, &ranking, note));
    Ok(Recall {
        ranking,
        note,
        delivered,
        contested,
    })
}

/// Drop what the judge is sure has nothing to do with the question. A question
/// that no memory fits then gets no note. `evidence.unfit` keeps what was dropped.
fn leave_out(ranking: &mut Ranking, evidence: &mut Evidence, judged: usize) {
    let (links, unfit) = (&evidence.links, &mut evidence.unfit);
    // Everything else ranks behind a whole window without a single match.
    if judged > 0 && unfit.len() == judged {
        ranking.hits.clear();
        return;
    }
    // One fact on the way to an answer can look unrelated on its own. A question
    // about the past has facts on the way but no lines, so they count as one.
    let mut lines: Vec<Vec<&Item>> = (links.lines.iter())
        .map(|line| line.iter().map(|step| &step.item).collect())
        .collect();
    if lines.is_empty() {
        lines.push(links.steps.iter().map(|link| &link.item).collect());
    }
    lines.retain(|line| line.iter().any(|item| !unfit.contains(*item)));
    let needed: BTreeSet<Item> = lines.into_iter().flatten().cloned().collect();
    unfit.retain(|item| !needed.contains(item));
    ranking.hits.retain(|hit| !unfit.contains(&hit.item));
}

async fn assemble(
    view: &dyn View,
    query: &Query<'_>,
    mut ranking: Ranking,
    links: chain::Links,
    deadline: Instant,
) -> Result<Recall, Unsure> {
    let budget = query.timeout;
    let direct = ranking.hits.len();
    if query.judge.is_some() {
        rank::expand(view, query, &mut ranking, deadline - budget / 3).await;
    }
    let mut evidence = Evidence::load(view, query, &ranking).await?;
    evidence.links = links;
    evidence.retire(view, query).await?;
    evidence.exclude(query)?;
    let found: BTreeSet<_> = ranking.hits[..direct]
        .iter()
        .filter(|r| evidence.text(&r.item).is_some())
        .map(|r| r.item.clone())
        .collect();
    let direct = found.len();
    ranking.hits.retain(|r| evidence.text(&r.item).is_some());
    if let Some(judge) = query.judge
        && !ranking.hits.is_empty()
    {
        let sources = evidence.sources();
        query.check(&sources).await?;
        let passages = ranking
            .hits
            .iter()
            .take(judge.candidate_limit())
            .map(|r| evidence.passage(&r.item))
            .collect::<Vec<_>>();
        let score_by = deadline - budget / 10;
        let scored = Query {
            score_by: Some(score_by),
            cancel: query.cancel.clone(),
            ..*query
        };
        let reads = judge.reads(query.question, &passages);
        let scores = if reads {
            let scoring = judge.score_recall(&scored, &passages, &sources);
            until(score_by, scoring).await
        } else {
            None
        };
        ranking.judge = Some(match scores {
            _ if !reads => Status::Skipped,
            None => Status::Late,
            Some(Err(error)) => Status::Failed(error.0),
            // A judge may read only the first ones. The others then rank behind
            // them, as they would beyond its limit.
            Some(Ok(scores))
                if !scores.is_empty()
                    && scores.len() <= passages.len()
                    && scores.iter().all(|s| s.score.is_none_or(f32::is_finite)) =>
            {
                let read = scores.len();
                let complete = scores.iter().all(|s| s.score.is_some());
                let floor = scores[0].floor;
                for (hit, score) in ranking.hits.iter_mut().zip(scores) {
                    // One from the period asked about can look unrelated alone.
                    if score.irrelevant && !hit.inside {
                        evidence.unfit.insert(hit.item.clone());
                    }
                    if complete {
                        hit.judged = score.score;
                    }
                    hit.advice = score.advice;
                }
                if complete {
                    ranking.hits.truncate(direct.max(read));
                    let judged = ranking.relevant(read, &found, floor);
                    let scored = &mut ranking.hits[..judged];
                    scored.sort_by(|a, b| {
                        b.judged
                            .partial_cmp(&a.judged)
                            .unwrap_or(std::cmp::Ordering::Equal)
                    });
                    if !scored.is_empty() {
                        let relevance = evidence.rank_support(scored);
                        evidence.break_ties(scored, query, relevance);
                        period::keep(scored);
                    }
                    let rest = &mut ranking.hits[judged..];
                    evidence.break_ties(rest, query, |hit| hit.score);
                    Status::Complete
                } else {
                    Status::Failed("incomplete relevance scores".into())
                }
            }
            Some(Ok(_)) => Status::Failed("invalid judge scores".into()),
        });
        if ranking.judge != Some(Status::Complete) {
            ranking.hits.truncate(direct);
        }
        leave_out(&mut ranking, &mut evidence, passages.len());
    }
    // Usage must not influence what the judge sees or its context.
    if ranking.judge != Some(Status::Complete) {
        evidence.break_ties(&mut ranking.hits, query, |hit| hit.score);
    }
    let page = until(
        deadline - budget / 20,
        pages::select(view, query, &ranking, &mut evidence),
    )
    .await
    .flatten();
    let turns = until(
        deadline - budget / 20,
        zoom::load(view, query, &ranking, &mut evidence),
    )
    .await
    .unwrap_or_default();
    finish(query, ranking, evidence, page, &turns).await
}
