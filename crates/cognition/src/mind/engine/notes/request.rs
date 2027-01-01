// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::mind::{
    ports::{Item, View},
    recall::Ranking,
};
use serde_json::{Value, json};

type Key = (Owner, String);

/// Time to select again after the deadline, and how often.
const RESIZE: Duration = Duration::from_millis(100);
const RESIZES: usize = 3;

impl Engine {
    /// Replace the visible set with just the retained engine notes.
    pub fn restore(&self, owner: &Owner, session: &str, notes: &[Note]) {
        self.restore_with_ranges(owner, session, notes, &[]);
    }

    /// Also include original UTF-8 byte ranges still in this request. Call
    /// again with the surviving notes and ranges after shortening.
    pub fn restore_with_ranges(
        &self,
        owner: &Owner,
        session: &str,
        notes: &[Note],
        ranges: &[Quote],
    ) {
        if let Some(facts) = &self.short_facts {
            facts.restore(owner, session, notes);
        }
        self.show(owner, session, notes, ranges);
    }

    /// Replace what the next request shows, leaving the record of delivered
    /// short facts alone. A host can call this before every message, so lines
    /// of the running conversation are not recalled into it.
    pub fn show(&self, owner: &Owner, session: &str, notes: &[Note], ranges: &[Quote]) {
        self.sessions
            .replace((owner.clone(), session.into()), notes, ranges);
    }

    #[must_use]
    pub fn path_counts(&self) -> PathCounts {
        self.sessions
            .counts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

// The index addresses the exact (id, revision) in this recorded Note.from.
// Dependencies that did not supply verbatim text have no entry.
pub(super) fn encode(mut note: Note, delivered: &[Quote]) -> Result<Note, PlugError> {
    if delivered.is_empty() {
        return Ok(note);
    }
    let mut body: Value =
        serde_json::from_str(&note.text).map_err(|_| PlugError("invalid memory data".into()))?;
    let mut spans = Vec::with_capacity(delivered.len());
    for q in delivered {
        let source = SourceRef::from(&q.line);
        let index = note
            .from
            .iter()
            .position(|r| *r == source)
            .ok_or_else(|| PlugError("missing delivered source".into()))?;
        spans.push((index, q.start, q.end));
    }
    body["moirai_ranges"] = json!(spans);
    note.text = body.to_string();
    Ok(note)
}

#[derive(serde::Deserialize)]
struct Retained {
    moirai_ranges: Vec<(usize, u32, u32)>,
}

impl Sessions {
    pub(super) fn replace(&self, key: Key, notes: &[Note], ranges: &[Quote]) {
        let mut visible = ranges.to_vec();
        for note in notes.iter().filter(|n| n.seen == Seen::ModelOnly) {
            let Ok(body) = serde_json::from_str::<Retained>(&note.text) else {
                continue;
            };
            for (index, start, end) in body.moirai_ranges {
                if let Some(source) = note.from.get(index) {
                    visible.push(Quote {
                        line: Ref::from(source),
                        start,
                        end,
                    });
                }
            }
        }
        visible.retain(|r| r.start < r.end);
        visible.sort_unstable_by(|a, b| (&a.line, a.start, a.end).cmp(&(&b.line, b.start, b.end)));
        visible.dedup();
        self.visible
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key, Arc::new(visible));
    }

    pub(super) fn snapshot(&self, key: &Key) -> Arc<Vec<Quote>> {
        self.visible
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(key.clone())
            .or_default()
            .clone()
    }

    pub(super) async fn recall(
        &self,
        view: &dyn View,
        mut query: Query<'_>,
        deadline: Instant,
        contested: &mut Option<(u64, u64)>,
        ranks: &mut Vec<(u64, RankAudit)>,
    ) -> Result<Option<(Note, Vec<Quote>)>, PlugError> {
        let limit = query.chars;
        let mut late = 0;
        loop {
            query.timeout = deadline.saturating_duration_since(crate::mind::now());
            if query.timeout.is_zero() {
                // What was found only has to be cut to size.
                late += 1;
                query.timeout = RESIZE;
                query.judge = None;
            }
            if late > RESIZES || query.cancel.is_cancelled() {
                return Ok(None);
            }
            let result = recall(view, &query).await.map_err(|e| PlugError(e.0))?;
            self.counts
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .observe(&result.ranking);
            *contested = result.contested;
            *ranks = result
                .ranking
                .hits
                .iter()
                .filter_map(|hit| match (&hit.item, hit.audit) {
                    (Item::Claim(seq), Some(audit)) => Some((*seq, audit)),
                    _ => None,
                })
                .collect();
            let Some(note) = result.note else {
                return Ok(None);
            };
            let original = note.text.chars().count();
            let note = encode(note, &result.delivered)?;
            let total = note.text.chars().count();
            if total <= limit {
                return Ok(Some((note, result.delivered)));
            }
            // Re-select whole entries with the measured framing cost. Never
            // truncate JSON or reuse provenance from a discarded selection.
            let room = limit.saturating_sub(total.saturating_sub(original));
            query.chars = if late > 0 {
                room.min(query.chars)
            } else {
                room
            };
            if query.chars == 0 {
                return Ok(None);
            }
        }
    }

    pub(super) async fn publish(
        &self,
        (key, given): (Key, Arc<Vec<Quote>>),
        (note, delivered): (Note, Vec<Quote>),
        (seat, view): (&dyn Withdrawals, &dyn View),
        cx: &Cx,
        deadline: Instant,
    ) -> Result<Option<Vec<Note>>, PlugError> {
        if note.from.is_empty()
            || !seat
                .fallen(&note.from)
                .await
                .map_err(|e| PlugError(e.0))?
                .is_empty()
        {
            return Err(PlugError("memory source unavailable".into()));
        }
        // A second follower can retire the selected facts or the raw lines
        // while the seat check is pending, without advancing its cursors.
        let sources: Vec<_> = note.from.iter().map(Ref::from).collect();
        if view
            .has_retired(&key.0, &sources)
            .await
            .map_err(|e| PlugError(e.0))?
        {
            return Ok(None);
        }
        let mut sessions = self.visible.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(current) = sessions.get_mut(&key) else {
            return Ok(Some(vec![]));
        };
        // Restoration replaces the Arc even if the shorter request is empty.
        if !Arc::ptr_eq(current, &given) || stopped(cx) {
            return Ok(Some(vec![]));
        }
        // The host may no longer be waiting, so a late note stays eligible.
        if crate::mind::now() >= deadline {
            return Ok(Some(vec![note]));
        }
        let mut next = given.as_ref().clone();
        next.extend(delivered);
        *current = Arc::new(next);
        Ok(Some(vec![note]))
    }
}

impl PathCounts {
    pub(super) fn observe(&mut self, ranking: &Ranking) {
        self.late = self.late.saturating_add(ranking.late());
        self.failed = self.failed.saturating_add(ranking.failed());
        for (&path, status) in &ranking.paths {
            let counts = match status {
                Status::Complete | Status::Skipped => continue,
                Status::Late => &mut self.late_by_path,
                Status::Failed(_) => &mut self.failed_by_path,
            };
            let count = counts.entry(path).or_default();
            *count = count.saturating_add(1);
        }
        match ranking.judge {
            Some(Status::Late) => self.judge_late = self.judge_late.saturating_add(1),
            Some(Status::Failed(_)) => self.judge_failed = self.judge_failed.saturating_add(1),
            Some(Status::Complete | Status::Skipped) | None => {}
        }
    }
}
