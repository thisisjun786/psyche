// SPDX-License-Identifier: MIT
use super::*;
use crate::mind::{ports::View, recall::Ranking};
use serde_json::{Value, json};

// The host can drop a pending call without polling it again. Cancellation
// alone is not evidence that the call was late.
pub(super) struct NoteTimer<'a> {
    pub sessions: &'a Sessions,
    pub deadline: Instant,
    pub opening: bool,
}

impl Drop for NoteTimer<'_> {
    fn drop(&mut self) {
        if crate::mind::now() >= self.deadline {
            let mut counts = self
                .sessions
                .counts
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            counts.note_late = counts.note_late.saturating_add(1);
            if self.opening {
                counts.opening_late = counts.opening_late.saturating_add(1);
            }
        }
    }
}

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
        let mut sessions = self.visible.lock().unwrap_or_else(PoisonError::into_inner);
        let current = sessions.entry(key).or_default();
        *current = Arc::new(Snapshot {
            ranges: visible,
            opening_owed: current.opening_owed,
        });
    }

    pub(super) fn snapshot(&self, key: &Key, opening: bool) -> Arc<Snapshot> {
        let mut sessions = self.visible.lock().unwrap_or_else(PoisonError::into_inner);
        let current = sessions.entry(key.clone()).or_default();
        if opening && !current.opening_owed {
            Arc::make_mut(current).opening_owed = true;
        }
        current.clone()
    }

    pub(super) async fn recall(
        &self,
        view: &dyn View,
        mut query: Query<'_>,
        shown: &[u64],
        deadline: Instant,
    ) -> Result<Option<(Note, Vec<Quote>)>, PlugError> {
        let budget = query.chars;
        loop {
            query.timeout = deadline.saturating_duration_since(crate::mind::now());
            if query.timeout.is_zero() || query.cancel.is_cancelled() {
                return Ok(None);
            }
            let result = after_opening(view, &query, shown)
                .await
                .map_err(|e| PlugError(e.0))?;
            self.counts
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .observe(&result.ranking);
            let Some(note) = result.note else {
                return Ok(None);
            };
            let original = note.text.chars().count();
            let note = encode(note, &result.delivered)?;
            let total = note.text.chars().count();
            if total <= budget {
                return Ok(Some((note, result.delivered)));
            }
            // Re-select whole entries with the measured framing cost. Never
            // truncate JSON or reuse provenance from a discarded selection.
            query.chars = budget.saturating_sub(total.saturating_sub(original));
            if query.chars == 0 {
                return Ok(None);
            }
        }
    }

    pub(super) async fn publish(
        &self,
        (key, given): (Key, Arc<Snapshot>),
        answers: Vec<(Note, Vec<Quote>)>,
        seat: &dyn Withdrawals,
        cx: &Cx,
        deadline: Instant,
    ) -> Result<Vec<Note>, PlugError> {
        let mut notes = Vec::new();
        let mut next = given.ranges.clone();
        for (note, delivered) in answers {
            if note.from.is_empty() {
                return Err(PlugError("memory source unavailable".into()));
            }
            next.extend(delivered);
            notes.push(note);
        }
        let sources = notes
            .iter()
            .flat_map(|n| &n.from)
            .cloned()
            .collect::<Vec<_>>();
        if !sources.is_empty()
            && !seat
                .fallen(&sources)
                .await
                .map_err(|e| PlugError(e.0))?
                .is_empty()
        {
            return Err(PlugError("memory source unavailable".into()));
        }
        let mut sessions = self.visible.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(current) = sessions.get_mut(&key) else {
            return Ok(vec![]);
        };
        // Restoration replaces the Arc even if the shorter request is empty.
        if !Arc::ptr_eq(current, &given) || stopped(cx) || crate::mind::now() >= deadline {
            return Ok(vec![]);
        }
        *current = Arc::new(Snapshot {
            ranges: next,
            opening_owed: false,
        });
        Ok(notes)
    }
}

impl PathCounts {
    pub(super) fn observe(&mut self, ranking: &Ranking) {
        self.late = self.late.saturating_add(ranking.late());
        self.failed = self.failed.saturating_add(ranking.failed());
        for (&path, status) in &ranking.paths {
            let counts = match status {
                Status::Complete => continue,
                Status::Late => &mut self.late_by_path,
                Status::Failed(_) => &mut self.failed_by_path,
            };
            let count = counts.entry(path).or_default();
            *count = count.saturating_add(1);
        }
        match ranking.judge {
            Some(Status::Late) => self.judge_late = self.judge_late.saturating_add(1),
            Some(Status::Failed(_)) => self.judge_failed = self.judge_failed.saturating_add(1),
            Some(Status::Complete) | None => {}
        }
    }
}
