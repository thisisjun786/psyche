// SPDX-License-Identifier: AGPL-3.0-only
//! Translate shared journal entries into safe cut points, never provider bytes.
use super::{Budget, Error, Group, Plan, Protect, Summary, Trigger, plan_groups};
use psys_types::*;
use std::collections::{BTreeSet, HashSet, VecDeque};

pub(crate) struct Batch {
    pub group: Group<u64>,
    pub lines: Vec<u64>,
    pub sources: BTreeSet<SourceRef>,
}

/// A prepared summary is only valid at this journal frontier.
pub struct Reduction {
    pub through: u64,
    pub(crate) candidates: Vec<super::RetentionCandidate>,
    plan: Plan<u64>,
    cut: u64,
    anchors: Anchors,
    from: Vec<SourceRef>,
    reason: String,
    views: super::overflow::Views,
    notice: &'static str,
    shrink: bool,
}

/// Why a cut happened whose summary was prepared beside the conversation.
pub const PREPARED: &str = "prepared summary";

impl Reduction {
    /// The last item that the summary replaces.
    pub(crate) fn cut(&self) -> u64 {
        self.cut
    }

    /// Bring a summary prepared at `through` up to the journal as it is now.
    /// The cut and what was open there are fixed. Everything recorded since
    /// stays in the tail in its order, so only what the summary says about the
    /// rest is worked out again: calls that still wait, and shortened results.
    ///
    /// A withdrawal, another cut or a change of model since then is the
    /// caller's to refuse. No text could be corrected for those.
    pub(crate) fn renew(&mut self, items: &[Item], shrink: bool) -> Result<(), Error> {
        self.through = items.last().ok_or(Error::NoProgress)?.seq;
        self.plan.pending = super::overflow::waiting(items, &self.anchors);
        self.views = super::overflow::views(items, self.cut, &self.anchors, self.shrink || shrink)?;
        self.notice = super::overflow::notice(items, &self.views);
        self.reason = PREPARED.into();
        Ok(())
    }

    /// Exact result sequences and masked byte ranges that finish will record.
    pub fn views(&self) -> &[(u64, std::ops::Range<usize>)] {
        &self.views
    }

    /// Append only the instruction. Local overflow recovery needs no model.
    pub fn request(&self, current: &Request) -> Option<Request> {
        let Summary::Append(text) = &self.plan.summary else {
            return None;
        };
        let mut next = current.clone();
        next.messages.push(ConversationItem {
            role: Role::User,
            blocks: vec![Block::Text(text.clone())],
        });
        Some(next)
    }

    /// Accept only a completed text answer. The host checks `through` under
    /// the session writer and rejects results invalidated in flight.
    pub fn finish(self, answer: Option<String>, notes: Vec<Note>) -> Result<Shortened, Error> {
        let (_, _, mut summary) = self.plan.finish(answer)?;
        if !summary.ends_with(self.notice) {
            summary.push_str(self.notice);
        }
        Ok(Shortened {
            cut: self.cut,
            summary,
            from: self.from,
            notes,
            anchors: self.anchors,
            reason: self.reason,
            views: self.views,
            marked: true,
        })
    }
}

pub(crate) fn outstanding(items: &[Item]) -> Anchors {
    let mut anchors = Anchors::default();
    let mut questions = Vec::new();
    for item in items {
        match &item.event {
            Entry::Answer { answer, .. }
                if matches!(answer.end, Some(Stop::Calls | Stop::Done)) =>
            {
                for block in &answer.blocks {
                    if let Block::Call { id, .. } = block {
                        anchors.open_calls.push(id.clone());
                    }
                }
            }
            Entry::Question { id, .. } => questions.push((item.run, *id)),
            Entry::QuestionClosed { id, .. } => questions.retain(|q| *q != (item.run, *id)),
            event => {
                if let Some((id, unknown)) = result(event) {
                    anchors.open_calls.retain(|call| call != id);
                    if unknown {
                        anchors.unknown_outcomes.push(id.into());
                    }
                }
            }
        }
    }
    anchors.unanswered_questions = questions.into_iter().map(|(_, id)| id.0).collect();
    anchors
}

fn result(event: &Entry) -> Option<(&str, bool)> {
    match event {
        Entry::ToolResult { id, how, .. } | Entry::LateTool { id, how, .. } => {
            Some((id, *how == How::Unknown))
        }
        Entry::ChildSettled(c) => Some((&c.call_id, c.how == ChildHow::Unknown)),
        _ => None,
    }
}

/// Only placements carry user text into the conversation. The caller maps
/// a placement back to its recorded arrival when charging the token cost.
pub(crate) fn batches(
    items: &[Item],
    fallen: &HashSet<&SourceRef>,
    cost: impl Fn(&Item) -> u64,
) -> Result<Vec<Batch>, Error> {
    let mut groups: Vec<Batch> = vec![];
    let mut slots = VecDeque::new();
    let mut previous = None;
    let mut deferred = HashSet::new();
    for item in items {
        if previous.is_some_and(|seq| seq >= item.seq) {
            return Err(Error::InvalidHistory);
        }
        previous = Some(item.seq);
        let start = slots.is_empty();
        let mut sources = BTreeSet::new();
        match &item.event {
            Entry::Answer { answer, .. }
                if matches!(answer.end, Some(Stop::Calls | Stop::Done)) =>
            {
                if !start {
                    return Err(Error::IncompleteBatch);
                }
                for b in &answer.blocks {
                    if let Block::Call { id, .. } = b {
                        slots.push_back(id.as_str());
                    }
                }
            }
            Entry::Placed(_) => {}
            Entry::Note(_, note) => {
                if note.from.iter().any(|s| fallen.contains(s)) {
                    continue;
                }
                sources.extend(note.from.iter().cloned());
            }
            Entry::Pending { id } => {
                if slots.pop_front() != Some(id.as_str()) {
                    return Err(Error::InvalidHistory);
                }
                deferred.insert(id.as_str());
            }
            event => {
                let Some((id, _)) = result(event) else {
                    continue;
                };
                if !deferred.remove(id) && slots.pop_front() != Some(id) {
                    return Err(Error::InvalidHistory);
                }
            }
        }
        if start {
            groups.push(Batch {
                group: Group {
                    id: item.seq,
                    tokens: 0,
                    protect: None,
                },
                lines: vec![],
                sources: BTreeSet::new(),
            });
        }
        let batch = groups.last_mut().ok_or(Error::InvalidHistory)?;
        batch.group.tokens = batch
            .group
            .tokens
            .checked_add(cost(item))
            .ok_or(Error::InvalidBudget)?;
        batch.lines.push(item.seq);
        batch.sources.extend(sources);
    }
    if !slots.is_empty() {
        return Err(Error::IncompleteBatch);
    }
    Ok(groups)
}

/// Pass `Session::items()` and costs for the exact replayed items. The
/// original record is borrowed. Only a `Shortened` entry may change the front.
pub fn plan(
    items: &[Item],
    policy: (Budget, Trigger<'_>),
    cost: impl Fn(&Item) -> u64,
) -> Result<Option<Reduction>, Error> {
    let (budget, trigger) = policy;
    let through = items.last().ok_or(Error::NoProgress)?.seq;
    let fallen: HashSet<_> = items
        .iter()
        .filter_map(|i| match &i.event {
            Entry::Withdrawn { source } => Some(source),
            _ => None,
        })
        .collect();
    let prior = super::replay::latest(items)?.map(|(_, s)| s);
    let mut from = BTreeSet::new();
    if let Some(s) = prior {
        if s.from.iter().any(|src| fallen.contains(src)) {
            return Err(Error::RebuildRequired);
        }
        from.extend(s.from.iter().cloned());
        for n in &s.notes {
            if !n.from.iter().any(|src| fallen.contains(src)) {
                from.extend(n.from.iter().cloned());
            }
        }
    }
    let trigger = match trigger {
        Trigger::TooLong {
            already_reduced, ..
        } => Trigger::TooLong {
            already_reduced,
            previous: prior.map_or("", |s| s.summary.as_str()),
        },
        other => other,
    };
    let mut visible = Vec::new();
    let mut lines = Vec::new();
    for b in batches(items, &fallen, cost)? {
        if prior.is_none_or(|s| b.group.id > s.cut) {
            from.extend(b.sources);
            visible.push(b.group);
            lines.push(b.lines);
        }
    }
    let work = outstanding(items);
    let mut missing = work.open_calls.clone();
    for group in &mut visible {
        let index = items
            .binary_search_by_key(&group.id, |i| i.seq)
            .map_err(|_| Error::InvalidHistory)?;
        if let Entry::Answer { answer, .. } = &items[index].event {
            let mut ids = Vec::new();
            for block in &answer.blocks {
                if let Block::Call { id, .. } = block {
                    if work.unknown_outcomes.contains(id) {
                        group.protect = Some(Protect::UnknownOutcome);
                    }
                    if work.open_calls.contains(id) {
                        ids.push(id.clone());
                        missing.retain(|c| c != id);
                    }
                }
            }
            if !ids.is_empty() {
                group.protect = Some(Protect::Pending(ids));
            }
        }
    }
    let Some(mut plan) = plan_groups(&visible, budget, trigger)? else {
        return Ok(None);
    };
    for id in missing {
        plan.pending
            .push_str(&format!("\nAwaiting a later result for call {id:?}"));
    }
    let index = items.partition_point(|i| i.seq < plan.first_kept);
    let prefix = &items[..index];
    let cut = prefix.last().ok_or(Error::NoProgress)?.seq;
    let anchors = outstanding(prefix);
    let reason = match trigger {
        Trigger::Automatic { .. } => "context limit",
        Trigger::Manual { .. } => "manual shortening",
        Trigger::TooLong { .. } => "request too long",
    }
    .to_owned();
    let shrink = !plan.short_views.is_empty() || matches!(trigger, Trigger::TooLong { .. });
    let views = super::overflow::views(items, cut, &anchors, shrink)?;
    let candidates = visible
        .into_iter()
        .zip(lines)
        .take_while(|(group, _)| group.id < plan.first_kept)
        .filter(|(group, _)| group.protect.is_none())
        .map(|(group, lines)| super::RetentionCandidate {
            first: group.id,
            lines,
            tokens: group.tokens,
        })
        .collect();
    Ok(Some(Reduction {
        candidates,
        through,
        notice: super::overflow::notice(items, &views),
        views,
        plan,
        cut,
        anchors,
        from: from.into_iter().collect(),
        reason,
        shrink,
    }))
}
