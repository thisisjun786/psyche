// SPDX-License-Identifier: AGPL-3.0-only
//! Rebuild an invalidated summary from bounded pieces of its original range.
use super::Error;
use super::journal::{Batch, batches, outstanding};
use psys_types::{Anchors, Entry, Item, Note, Shortened, SourceRef};
use std::collections::{BTreeSet, HashSet};

#[derive(Debug, PartialEq, Eq)]
pub enum FoldError {
    Policy(Error),
    TooLong { first: u64 },
    Withdrawn,
}

const SHORT: &str = "[Tool results shortened]";

fn withdrawals<'a>(items: &'a [Item], fallen: &'a [SourceRef]) -> HashSet<&'a SourceRef> {
    fallen
        .iter()
        .chain(items.iter().filter_map(|i| match &i.event {
            Entry::Withdrawn { source } => Some(source),
            _ => None,
        }))
        .collect()
}

/// Select whole original groups through an inclusive sequence, even before
/// a first shortening. Later withdrawals still invalidate earlier notes.
pub fn surviving_groups(
    items: &[Item],
    through: u64,
    fallen: &[SourceRef],
) -> Result<Vec<Vec<u64>>, Error> {
    let end = items
        .binary_search_by_key(&through, |i| i.seq)
        .map_err(|_| Error::InvalidHistory)?;
    Ok(batches(&items[..=end], &withdrawals(items, fallen), |_| 0)?
        .into_iter()
        .map(|group| group.lines)
        .collect())
}

pub struct Fold<'log> {
    original: &'log [Item],
    cost: Box<dyn Fn(&Item) -> u64 + Send + Sync + 'log>,
    target: u64,
    groups: Vec<Batch>,
    cut: u64,
    anchors: Anchors,
    notes: Vec<Note>,
    views: super::overflow::Views,
    notice: &'static str,
    waiting: String,
    ends: BTreeSet<u64>,
}

pub struct Piece<'a> {
    fold: &'a Fold<'a>,
    views: super::overflow::Views,
    largest: usize,
    short_budget: Option<u64>,
    target: u64,
    previous: Option<(&'a str, &'a [SourceRef])>,
    groups: &'a [Batch],
}

pub enum Step<'a> {
    Ask(Piece<'a>),
    Done(Shortened),
}

impl<'log> Fold<'log> {
    fn item(&self, seq: u64) -> &Item {
        // All sequences come from batches over this exact original slice.
        &self.original[self
            .original
            .binary_search_by_key(&seq, |i| i.seq)
            .expect("batch item")]
    }

    pub fn groups(&self) -> impl Iterator<Item = &[u64]> {
        self.groups.iter().map(|b| b.lines.as_slice())
    }

    /// Use the last shortening's original prefix. The full journal supplies
    /// withdrawals recorded later, including those that occurred while closed.
    pub fn new(
        items: &'log [Item],
        fallen: &[SourceRef],
        cost: impl Fn(&Item) -> u64 + Send + Sync + 'log,
    ) -> Result<Self, FoldError> {
        let (target, old) = super::replay::latest(items)
            .map_err(FoldError::Policy)?
            .ok_or(FoldError::Policy(Error::InvalidHistory))?;
        let end = items
            .binary_search_by_key(&old.cut, |i| i.seq)
            .map_err(|_| FoldError::Policy(Error::InvalidHistory))?;
        let original = &items[..=end];
        let anchors = outstanding(original);
        if !old.matches_cut(old.cut, &anchors) {
            return Err(FoldError::Policy(Error::InvalidHistory));
        }
        let gone = withdrawals(items, fallen);
        let groups = batches(original, &gone, &cost).map_err(FoldError::Policy)?;
        let notes = old
            .notes
            .iter()
            .filter(|n| !n.from.iter().any(|s| gone.contains(s)))
            .cloned()
            .collect();
        let views =
            super::overflow::views(items, old.cut, &anchors, false).map_err(FoldError::Policy)?;
        Ok(Self {
            notice: super::overflow::notice(items, &views),
            waiting: super::overflow::waiting(items, &anchors),
            ends: super::overflow::ends(original),
            original,
            cost: Box::new(cost),
            target,
            groups,
            cut: old.cut,
            views,
            anchors,
            notes,
        })
    }

    /// Estimates can overcharge an indivisible group, particularly a file
    /// the model reads only by name. Let the provider decide for that group
    /// alone before falling back to an excerpt.
    pub(crate) fn estimated<'a>(
        &'a self,
        saved: Option<&'a Entry>,
        available: u64,
        measure: impl Fn(&str) -> u64,
    ) -> Result<Step<'a>, FoldError> {
        match self.resume(saved, available, &measure) {
            Err(FoldError::TooLong { .. }) => {
                let mut step = self.resume(saved, u64::MAX, measure)?;
                if let Step::Ask(piece) = &mut step {
                    piece.groups = &piece.groups[..1];
                }
                Ok(step)
            }
            other => other,
        }
    }

    /// Available tokens exclude fixed settings, instructions and response
    /// reserve. The callback charges the prior summary including its framing.
    pub fn resume<'a>(
        &'a self,
        saved: Option<&'a Entry>,
        available: u64,
        measure: impl Fn(&str) -> u64,
    ) -> Result<Step<'a>, FoldError> {
        let mut start = 0;
        let previous = saved.and_then(|p| {
            let Entry::RebuildProgress {
                target,
                upto,
                summary,
                from,
            } = p
            else {
                return None;
            };
            let count = self.groups.partition_point(|g| g.group.id <= *upto);
            let prefix = &self.groups[..count];
            let sources: BTreeSet<_> = prefix.iter().flat_map(|g| &g.sources).collect();
            let valid = *target == self.target
                && !summary.trim().is_empty()
                && prefix.last().and_then(|g| g.lines.last()) == Some(upto)
                && sources.into_iter().eq(from);
            if valid {
                start = count;
            }
            valid.then_some((summary.as_str(), from.as_slice()))
        });
        let rest = &self.groups[start..];
        let Some(first) = rest.first() else {
            let mut summary = previous.map_or_else(String::new, |p| p.0.to_owned());
            summary.push_str(&self.waiting);
            if !summary.ends_with(self.notice) {
                summary.push_str(self.notice);
            }
            return Ok(Step::Done(Shortened {
                cut: self.cut,
                views: self.views.clone(),
                summary,
                from: previous.map_or_else(Vec::new, |p| p.1.to_vec()),
                anchors: self.anchors.clone(),
                notes: self.notes.clone(),
                reason: "withdrawn source".into(),
                marked: true,
            }));
        };
        let too_long = FoldError::TooLong {
            first: first.group.id,
        };
        let Some(mut left) = available.checked_sub(previous.map_or(0, |p| measure(p.0))) else {
            return Err(too_long);
        };
        let largest = first
            .lines
            .iter()
            .filter_map(|&seq| match &self.item(seq).event {
                Entry::ToolResult { view, .. } | Entry::LateTool { view, .. } => Some(view.len()),
                _ => None,
            })
            .max()
            .unwrap_or(0);
        let short_budget = if largest > 0 {
            left.checked_sub(measure(SHORT))
        } else {
            None
        };
        let mut count = 0;
        for group in rest {
            let Some(next) = left.checked_sub(group.group.tokens) else {
                break;
            };
            left = next;
            count += 1;
        }
        let piece = Piece {
            fold: self,
            largest,
            short_budget,
            views: vec![],
            target: self.target,
            previous,
            groups: &rest[..count.max(1)],
        };
        Ok(Step::Ask(if count == 0 {
            piece.too_long()?
        } else {
            piece
        }))
    }
}

impl Piece<'_> {
    pub fn previous(&self) -> Option<&str> {
        self.previous.map(|p| p.0)
    }

    pub fn items(&self) -> impl Iterator<Item = u64> + '_ {
        self.groups.iter().flat_map(|g| g.lines.iter().copied())
    }

    /// Use the same typed ranges as Shortened when preparing this private input.
    pub fn views(&self) -> &[(u64, std::ops::Range<usize>)] {
        &self.views
    }

    /// Append this text to the fold instruction when present.
    pub fn notice(&self) -> Option<&'static str> {
        (!self.views.is_empty()).then_some(SHORT)
    }

    /// Reduce the group count first, then the largest visible result length.
    pub fn too_long(mut self) -> Result<Self, FoldError> {
        if self.groups.len() > 1 {
            self.groups = &self.groups[..self.groups.len() / 2];
            return Ok(self);
        }
        let first = self.groups[0].group.id;
        let error = FoldError::TooLong { first };
        let Some(budget) = self.short_budget else {
            return Err(error);
        };
        // Work on temporary copies only while charging the caller's cost. The
        // host receives ranges, never a second journal or provider encoding.
        let mut inputs: Vec<_> = self
            .items()
            .map(|seq| self.fold.item(seq).clone())
            .collect();
        let mut largest = self.largest;
        while largest > 0 {
            let cap = largest / 2;
            largest = 0;
            let mut total = 0u64;
            let mut ranges = vec![];
            for item in &mut inputs {
                if let Entry::ToolResult {
                    text,
                    view,
                    gaps,
                    repeats,
                    ..
                }
                | Entry::LateTool {
                    text,
                    view,
                    gaps,
                    repeats,
                    ..
                } = &mut item.event
                {
                    let gaps = &psys_types::output::lasting(gaps, repeats);
                    let end = self.fold.ends.contains(&item.seq);
                    *view = psys_types::output::narrow(text, view, view, gaps, end, cap)
                        .ok_or(FoldError::Policy(Error::InvalidHistory))?;
                    largest = largest.max(psys_types::output::kept(view, gaps));
                    ranges.push((item.seq, view.clone()));
                }
                total = total
                    .checked_add((self.fold.cost)(item))
                    .ok_or(FoldError::Policy(Error::InvalidBudget))?;
            }
            if total <= budget {
                self.largest = largest;
                self.views = ranges;
                return Ok(self);
            }
        }
        Err(error)
    }

    /// Only a completed answer can advance the cursor. Recheck all sources,
    /// including those inherited from an earlier piece, before saving.
    pub fn finish(self, mut summary: String, fallen: &[SourceRef]) -> Result<Entry, FoldError> {
        if summary.trim().is_empty() {
            return Err(FoldError::Policy(Error::EmptySummary));
        }
        if (self.notice().is_some() || self.previous().is_some_and(|s| s.ends_with(SHORT)))
            && !summary.ends_with(SHORT)
        {
            summary.push('\n');
            summary.push_str(SHORT);
        }
        let mut from: BTreeSet<_> = self.previous.into_iter().flat_map(|p| p.1).collect();
        from.extend(self.groups.iter().flat_map(|g| &g.sources));
        if fallen.iter().any(|s| from.contains(s)) {
            return Err(FoldError::Withdrawn);
        }
        let upto = self
            .items()
            .last()
            .ok_or(FoldError::Policy(Error::NoProgress))?;
        Ok(Entry::RebuildProgress {
            target: self.target,
            upto,
            summary,
            from: from.into_iter().cloned().collect(),
        })
    }
}
