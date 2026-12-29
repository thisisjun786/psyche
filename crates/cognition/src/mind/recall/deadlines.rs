// SPDX-License-Identifier: AGPL-3.0-only
//! Resolve a single deadline from the owner's current recall view. The host
//! supplies structured dates and revision selectors, never a ranked search
//! result or a date guessed from the wording of a claim.
use super::{
    Moment, Owner, Ref, Unsure, View,
    origins::{Origins, view_lines},
};
use crate::mind::{
    claim::{Kind, Span},
    period,
    ports::{Kept, Mark},
};
use crate::ontology::{ActionCheck, Binding, Consumer, Decision, Impact, ReadId, Resolution};
use std::collections::{BTreeMap, BTreeSet};

/// Meaning of a missing endpoint in the supporting claim's half-open span.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Missing {
    Unbounded,
    Uncertain,
}

#[derive(Clone, Copy, Debug)]
pub struct Exception {
    pub revision: u64,
    /// Original claim this qualifies. A correction to that claim does not
    /// change the revision selector or retire the exception.
    pub of: u64,
}

#[derive(Clone, Copy, Debug)]
pub struct Date {
    pub due: Moment,
    pub exception: Option<Exception>,
    pub start: Missing,
    pub end: Missing,
}

/// Complete inventory for one subject and deadline, keyed by claim record.
/// Include earlier versions for historical reads. The view determines which
/// records and corrections are visible at the requested knowledge cutoff.
pub struct Deadlines<'a> {
    pub owner: &'a Owner,
    pub dates: &'a BTreeMap<u64, Date>,
}

#[derive(Debug)]
pub struct Answer {
    mark: Mark,
    resolution: Resolution,
    origins: BTreeMap<Moment, BTreeSet<Ref>>,
}

impl Answer {
    pub fn resolution(&self) -> Resolution {
        self.resolution
    }

    /// Distinct origins of the quoted sources for each applicable date.
    pub fn origins(&self) -> &BTreeMap<Moment, BTreeSet<Ref>> {
        &self.origins
    }

    pub fn known(&self) -> Option<Moment> {
        if self.resolution == Resolution::Known {
            self.origins.keys().next().copied()
        } else {
            None
        }
    }
}

#[derive(Default)]
struct Candidates {
    dates: BTreeMap<Moment, BTreeSet<Ref>>,
    possible: BTreeSet<Moment>,
}

impl Candidates {
    fn include(&mut self, row: Kept, date: Date, at: Moment) {
        let Span { from, to } = row.claim.held;
        if from.is_some_and(|start| at < start) || to.is_some_and(|end| at >= end) {
            return;
        }
        if (from.is_none() && date.start == Missing::Uncertain)
            || (to.is_none() && date.end == Missing::Uncertain)
        {
            self.possible.insert(date.due);
        } else {
            self.dates
                .entry(date.due)
                .or_default()
                .extend(row.claim.evidence.into_iter().map(|q| q.line));
        }
    }

    fn answer(self, mark: Mark) -> Answer {
        let resolution = if self.dates.len() > 1 {
            Resolution::Contested
        } else if self.possible.iter().any(|d| !self.dates.contains_key(d)) {
            Resolution::Partial
        } else if self.dates.is_empty() {
            Resolution::Unknown
        } else {
            Resolution::Known
        };
        Answer {
            mark,
            resolution,
            origins: self.dates,
        }
    }
}

impl Deadlines<'_> {
    /// Read from a synchronized view. An update during resolution
    /// invalidates the entire answer, including a possible fallback.
    pub async fn resolve(
        &self,
        view: &dyn View,
        revision: u64,
        at: Moment,
        known_by: Option<Moment>,
    ) -> Result<Answer, Unsure> {
        let mark = view.mark(self.owner).await?;
        let ids: Vec<_> = self.dates.keys().copied().collect();
        let mut rows = view.recallable_at(self.owner, &ids, known_by).await?;
        rows.retain(|row| !row.claim.fiction && row.claim.kind == Kind::Fact);
        self.validate(&rows)?;
        let visible: Vec<_> = rows.iter().map(|row| row.seq).collect();
        let verdicts: Vec<_> = view
            .verdicts(self.owner, &visible)
            .await?
            .into_iter()
            .map(|(_, verdict)| verdict)
            .collect();
        // Replay each scope separately. A correction can neither erase an
        // exception via its general rule nor link to a hidden successor.
        let mut general = Vec::new();
        let mut specific = Vec::new();
        for row in rows {
            match self.dates[&row.seq].exception {
                None => general.push(row),
                Some(e) if e.revision == revision => specific.push(row),
                Some(_) => {}
            }
        }
        let candidates = |scope: &[Kept]| {
            let mut result = Candidates::default();
            for row in period::project(scope, &verdicts, known_by, |_| true) {
                let date = self.dates[&row.seq];
                result.include(row, date, at);
            }
            result
        };
        let mut selected = candidates(&specific);
        if selected.dates.is_empty() {
            let mut fallback = candidates(&general);
            fallback.possible.extend(selected.possible);
            selected = fallback;
        }

        let quotes = selected.dates.values().flatten().cloned().collect();
        let lines = view_lines(view, self.owner, &quotes).await?;
        let origins = Origins::follow(view, self.owner, &lines, &quotes, |line| {
            known_by.is_none_or(|cut| line.at <= cut)
        })
        .await?;
        for sources in selected.dates.values_mut() {
            *sources = origins.distinct(sources.iter()).into_iter().collect();
        }
        if view.mark(self.owner).await? != mark {
            return Err(Unsure("deadline view changed".into()));
        }
        Ok(selected.answer(mark))
    }

    fn validate(&self, rows: &[Kept]) -> Result<(), Unsure> {
        let mut visible = BTreeSet::new();
        for row in rows {
            let Span { from, to } = row.claim.held;
            if from.zip(to).is_some_and(|(start, end)| start >= end) {
                return Err(Unsure("invalid deadline interval".into()));
            }
            visible.insert(row.seq);
        }
        // Check only visible edges. A private or withdrawn record cannot
        // disclose its existence through a cycle error.
        let mut checked = BTreeSet::new();
        for &id in &visible {
            let mut path = BTreeSet::new();
            let mut current = id;
            while visible.contains(&current) && !checked.contains(&current) {
                if !path.insert(current) {
                    return Err(Unsure("deadline exception cycle".into()));
                }
                let Some(parent) = self.dates[&current].exception else {
                    break;
                };
                current = parent.of;
            }
            checked.extend(path);
        }

        Ok(())
    }
}

/// The host keeps this pending across corrections and withdrawals. A release
/// hands the date to the scheduler once. It never sends a notification.
pub struct PendingReminder {
    binding: Option<Binding>,
    revision: u64,
}

impl PendingReminder {
    pub fn new(reminder: u128, binding: u128, revision: u64) -> Self {
        Self {
            binding: Some(Binding {
                consumer: Consumer::Reminder(reminder),
                id: binding,
            }),
            revision,
        }
    }

    /// Re-read now, inside the host's scheduling boundary. Return the fresh
    /// read and binding only if the exact date is authorized, the inventory
    /// still covers the request and the seat still agrees with the view mark.
    pub async fn release(
        &mut self,
        view: &dyn View,
        deadlines: &Deadlines<'_>,
        at: Moment,
        impact: &Impact,
        authorize: impl FnOnce(Binding, Moment, Mark) -> Option<(ReadId, Binding)>,
    ) -> Result<Option<Moment>, Unsure> {
        let Some(binding) = self.binding else {
            return Ok(None);
        };
        let answer = deadlines.resolve(view, self.revision, at, None).await?;
        let Some(due) = answer.known() else {
            return Ok(None);
        };
        let decision = impact.recheck(binding, |candidate| {
            let (read, binding) = authorize(candidate, due, answer.mark)?;
            Some(ActionCheck {
                read,
                binding,
                evidence: answer.resolution(),
                permitted: true,
            })
        });
        if decision != Decision::Current {
            return Ok(None);
        }
        self.binding = None;
        Ok(Some(due))
    }
}
