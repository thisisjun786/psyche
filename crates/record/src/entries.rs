// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Typed entries share the session sequence with starts and launch receipts.
use crate::{Session, Store, StoreError, codec};
use psyche_types::events::Event;
use psyche_types::*;
use serde_json::json;
use std::collections::{HashMap, HashSet, VecDeque};

#[derive(Clone, Default)]
pub(super) struct State {
    visits: usize,
    children: Option<ChildHistory>,
    running: HashSet<String>,
    questions: HashMap<(RunId, QuestionId), String>,
    closed: HashSet<(RunId, QuestionId)>,
    asking: HashSet<String>,
    /// A person said yes and the call has no outcome yet. It may start much later.
    approved: HashSet<String>,
    pending: VecDeque<String>,
    next_act: HashMap<RunId, u64>,
    proposed: HashMap<(RunId, u64), u64>,
    fallen: HashSet<SourceRef>,
    calls: HashMap<String, (RunId, u64)>,
    results: HashSet<(RunId, u64)>,
    outputs: HashMap<String, usize>,
    deferred: HashSet<String>,
    arrived: HashSet<MessageId>,
    placed: HashSet<MessageId>,
    unknown: Vec<(u64, String)>,
}
impl State {
    pub(super) fn completed(&self, run: RunId, id: u64) -> bool {
        self.results.contains(&(run, id))
    }

    fn can_defer(&self, id: &str) -> bool {
        self.running.contains(id) || self.asking.contains(id) || self.approved.contains(id)
    }

    // A rejected item must leave the order intact for the next attempt.
    pub(super) fn check(
        &mut self,
        key: &SessionKey,
        item: &Item,
        prior: &[Item],
        staged: &[Item],
    ) -> bool {
        self.visits += 1;
        let Some(children) = &mut self.children else {
            let Entry::Opened(o) = &item.event else {
                return false;
            };
            if item.seq != 1
                || o.affinity.owner != key.owner
                || o.tools.windows(2).any(|t| t[0].name >= t[1].name)
                || o.parent
                    .as_ref()
                    .is_some_and(|p| p.grant != o.grant || p.parent.owner != key.owner)
            {
                return false;
            }
            self.children = Some(ChildHistory::new(key.clone(), o.grant.clone()));
            return true;
        };
        match &item.event {
            Entry::Opened(_) => false,
            Entry::Question { id, call_id, .. } => {
                if self.questions.contains_key(&(item.run, *id)) {
                    return false;
                }
                self.questions.insert((item.run, *id), call_id.clone());
                self.asking.insert(call_id.clone());
                true
            }
            Entry::QuestionClosed { id, yes } => {
                let Some(call) = self.questions.get(&(item.run, *id)) else {
                    return false;
                };
                if !self.closed.insert((item.run, *id)) {
                    return false;
                }
                self.asking.remove(call);
                if *yes {
                    self.approved.insert(call.clone());
                }
                true
            }
            Entry::ChildStarted(start) => {
                children.start(start.clone()).is_ok() && self.running.insert(start.call_id.clone())
            }
            Entry::ChildSettled(end) => {
                let id = &end.call_id;
                if (!self.deferred.contains(id) && self.pending.front() != Some(id))
                    || children.settle(end.clone()).is_err()
                {
                    return false;
                }
                self.running.remove(id);
                self.approved.remove(id);
                self.calls.remove(id);
                if !self.deferred.remove(id) {
                    self.pending.pop_front();
                }
                if end.how == ChildHow::Unknown {
                    self.unknown.push((item.seq, id.clone()));
                }
                true
            }
            Entry::Pending { id } => {
                if self.pending.front() != Some(id) || !self.can_defer(id) {
                    return false;
                }
                self.pending.pop_front();
                self.deferred.insert(id.clone())
            }
            Entry::ToolResult {
                id,
                text,
                view,
                how,
            }
            | Entry::LateTool {
                id,
                text,
                view,
                how,
            } => {
                if text.get(view.clone()).is_none() || self.running.contains(id) {
                    return false;
                }
                if matches!(item.event, Entry::LateTool { .. }) {
                    if !self.deferred.remove(id) {
                        return false;
                    }
                } else if self.pending.front() == Some(id) {
                    self.pending.pop_front();
                } else {
                    return false;
                }
                self.approved.remove(id);
                if *how == How::Unknown {
                    self.unknown.push((item.seq, id.clone()));
                }
                if let Some(act) = self.calls.remove(id) {
                    self.results.insert(act);
                }
                self.outputs.insert(id.clone(), prior.len() + staged.len());
                true
            }
            Entry::Words(m) => self.arrived.insert(m.id),
            Entry::Placed(id) => {
                self.pending.is_empty() && self.arrived.contains(id) && self.placed.insert(*id)
            }
            Entry::Note(_, _) => self.pending.is_empty(),
            Entry::Answer { answer, .. } => {
                if !self.pending.is_empty() {
                    return false;
                }
                if answer.end == Some(Stop::Calls) {
                    let mut calls = VecDeque::new();
                    let mut seen = HashSet::new();
                    for b in &answer.blocks {
                        if let Block::Call { id, .. } = b {
                            if id.is_empty() || self.deferred.contains(id) || !seen.insert(id) {
                                return false;
                            }
                            calls.push_back(id.clone())
                        }
                    }
                    // The loop numbers calls across answers, starting at zero per run.
                    let next = self.next_act.entry(item.run).or_default();
                    for id in &calls {
                        self.proposed.insert((item.run, *next), item.seq);
                        self.calls.insert(id.clone(), (item.run, *next));
                        *next += 1;
                    }
                    self.pending = calls;
                    return !self.pending.is_empty();
                }
                true
            }
            Entry::Shortened(s) => {
                let mut seen = HashSet::new();
                for (id, range) in &s.views {
                    let Some(&index) = self.outputs.get(id) else {
                        return false;
                    };
                    let Some(output) = prior.get(index).or_else(|| staged.get(index - prior.len()))
                    else {
                        return false;
                    };
                    let (Entry::ToolResult { text, .. } | Entry::LateTool { text, .. }) =
                        &output.event
                    else {
                        return false;
                    };
                    if !seen.insert(id) || text.get(range.clone()).is_none() {
                        return false;
                    }
                }
                s.cut < item.seq
                    && !s.reason.is_empty()
                    && self
                        .unknown
                        .iter()
                        .take_while(|(seq, _)| *seq <= s.cut)
                        .all(|(_, id)| s.anchors.unknown_outcomes.contains(id))
            }
            Entry::ModelChanged { reason, .. } => !reason.is_empty(),
            Entry::Loop(Event::Result { id }) => {
                self.results.insert((item.run, *id));
                true
            }
            Entry::Withdrawn { source } => {
                self.fallen.insert(source.clone());
                true
            }
            Entry::RebuildProgress { target, upto, .. } => upto <= target && *target < item.seq,
            Entry::PlugFailed { plug, outlet, why } => [plug, outlet, why]
                .iter()
                .all(|s| !s.trim().is_empty() && !s.contains(['\n', '\r'])),
            Entry::Loop(_) | Entry::Ended { .. } | Entry::Used(_) | Entry::Retrying { .. } => true,
        }
    }
}
impl<S: Store> Session<S> {
    pub fn proposed(&self, run: RunId, id: u64) -> Option<u64> {
        self.checked.proposed.get(&(run, id)).copied()
    }

    pub fn rebuild_progress(&self, target: u64) -> Option<&Item> {
        self.items.iter().rev().find(|item| {
            matches!(&item.event, Entry::RebuildProgress{target:t,from,..}
                if *t==target && from.iter().all(|s| !self.checked.fallen.contains(s)))
        })
    }
    pub fn items(&self) -> Result<Vec<Item>, StoreError> {
        Ok(self.items.clone())
    }

    /// Number of typed items visited by the journal validator since open.
    pub fn validation_visits(&self) -> usize {
        self.checked.visits
    }

    /// Return the requested item, including any conversion to a late result.
    pub async fn record(&mut self, event: Entry) -> Result<Item, StoreError> {
        self.record_at(now()?, event).await
    }

    /// One durable append, including any generated pending results.
    pub async fn record_batch(&mut self, events: Vec<Entry>) -> Result<Vec<Item>, StoreError> {
        self.record_batch_at(now()?, events).await
    }

    pub async fn record_at(&mut self, at: At, event: Entry) -> Result<Item, StoreError> {
        self.record_batch_at(at, vec![event])
            .await?
            .pop()
            .ok_or(codec::BAD)
    }

    pub async fn record_batch_at(
        &mut self,
        at: At,
        events: Vec<Entry>,
    ) -> Result<Vec<Item>, StoreError> {
        if let Some(error) = &self.failed {
            return Err(error.clone());
        }
        if events.is_empty() {
            return Ok(Vec::new());
        }
        // Placements and withdrawals with notes need only a small undo log.
        // Keep a snapshot of validator indexes for arbitrary compound changes.
        let simple = events.iter().all(|e| {
            matches!(
                e,
                Entry::Words(_)
                    | Entry::Placed(_)
                    | Entry::Withdrawn { .. }
                    | Entry::Note(..)
                    | Entry::Shortened(_)
                    | Entry::RebuildProgress { .. }
                    | Entry::PlugFailed { .. }
                    | Entry::Ended { .. }
                    | Entry::Used(_)
                    | Entry::Retrying { .. }
            )
        });
        let saved = (events.len() > 1 && !simple).then(|| self.checked.clone());
        let mut added = Vec::new();
        let mut batch = Vec::new();
        let mut lines = Vec::new();
        for event in events {
            if let Entry::Withdrawn { source } = &event
                && !self.checked.fallen.contains(source)
            {
                added.push(source.clone());
            }
            if let Err(error) = self.prepare(at, event, &mut batch, &mut lines) {
                if let Some(state) = saved {
                    self.checked = state;
                } else if simple {
                    for item in &batch[..lines.len()] {
                        match &item.event {
                            Entry::Words(m) => {
                                self.checked.arrived.remove(&m.id);
                            }
                            Entry::Placed(id) => {
                                self.checked.placed.remove(id);
                            }
                            _ => {}
                        }
                    }
                    for source in added {
                        self.checked.fallen.remove(&source);
                    }
                }
                return Err(error);
            }
        }
        self.append_batch(lines).await?;
        self.items.extend_from_slice(&batch);
        Ok(batch)
    }
}

fn now() -> Result<At, StoreError> {
    let elapsed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| StoreError::Unsure("invalid clock".into()))?;
    Ok(At(elapsed
        .as_millis()
        .try_into()
        .map_err(|_| StoreError::Unsure("time overflow".into()))?))
}

impl<S: Store> Session<S> {
    fn prepare(
        &mut self,
        at: At,
        mut event: Entry,
        batch: &mut Vec<Item>,
        lines: &mut Vec<Json>,
    ) -> Result<(), StoreError> {
        event = match event {
            Entry::ToolResult {
                id,
                text,
                how,
                view,
            } if self.checked.deferred.contains(&id) => Entry::LateTool {
                id,
                text,
                how,
                view,
            },
            other => other,
        };
        let mask = |s: &mut String| {
            *s = psyche_masking::file_content(&psyche_masking::exact(&self.hidden, s), false)
        };
        match &mut event {
            Entry::Opened(o) => o.tools.sort_by(|a, b| a.name.cmp(&b.name)),
            Entry::Note(_, n) => mask(&mut n.text),
            Entry::PlugFailed { plug, outlet, why } => {
                for (field, fallback) in [
                    (plug, "unnamed"),
                    (outlet, "unnamed"),
                    (why, "no reason given"),
                ] {
                    mask(field);
                    *field = field.split_whitespace().collect::<Vec<_>>().join(" ");
                    if field.is_empty() {
                        field.push_str(fallback);
                    }
                }
            }
            Entry::RebuildProgress { summary, .. } => mask(summary),
            Entry::ToolResult {
                text, view, how, ..
            }
            | Entry::LateTool {
                text, view, how, ..
            } => {
                let status = match how {
                    How::Cut => "\n[tool stopped]",
                    How::Unknown => "\n[tool outcome unknown]",
                    How::Done | How::Blocked | How::Failed => "",
                };
                if !status.is_empty() {
                    mask_tail(text, &self.hidden);
                }
                mask(text);
                text.push_str(status);
                view.start = text.ceil_char_boundary(view.start);
                view.end = text.floor_char_boundary(view.end);
                if view.start > view.end {
                    view.start = view.end;
                }
            }
            Entry::ChildSettled(c) => mask(&mut c.result),
            Entry::Shortened(s) => {
                for n in &mut s.notes {
                    mask(&mut n.text)
                }
            }
            Entry::Loop(_)
            | Entry::Words(_)
            | Entry::Placed(_)
            | Entry::Pending { .. }
            | Entry::Answer { .. }
            | Entry::Used(_)
            | Entry::Question { .. }
            | Entry::QuestionClosed { .. }
            | Entry::Withdrawn { .. }
            | Entry::ModelChanged { .. }
            | Entry::ChildStarted(_)
            | Entry::Retrying { .. }
            | Entry::Ended { .. } => {}
        }
        let base = self.lines.len() as u64 + 1;
        let start = batch.len();
        let first = base + start as u64;
        let mut push = |event| {
            batch.push(Item {
                at,
                revision: 1,
                seq: base + batch.len() as u64,
                run: self.run,
                event,
            })
        };
        let target = match &event {
            Entry::ToolResult { id, .. } => Some(id),
            Entry::ChildSettled(end) if !self.checked.deferred.contains(&end.call_id) => {
                Some(&end.call_id)
            }
            _ => None,
        };
        if let Some(target) = target {
            for id in &self.checked.pending {
                if id == target {
                    break;
                }
                if !self.checked.can_defer(id) {
                    return Err(StoreError::Damaged { seq: first });
                }
                push(Entry::Pending { id: id.clone() });
            }
        }
        push(event);
        for (index, item) in batch.iter().enumerate().skip(start) {
            let data = codec::encode(item);
            if codec::decode(&data).as_ref() != Ok(item)
                || !self
                    .checked
                    .check(self.writer.key(), item, &self.items, &batch[..index])
            {
                // Only generated placeholders can precede a rejected item.
                for previous in batch[start..index].iter().rev() {
                    if let Entry::Pending { id } = &previous.event {
                        self.checked.deferred.remove(id);
                        self.checked.pending.push_front(id.clone());
                    }
                }
                return Err(StoreError::Damaged { seq: item.seq });
            }
            lines.push(Json(json!({"item":data}).to_string()));
        }
        Ok(())
    }
}

fn mask_tail(text: &mut String, hidden: &[String]) {
    let limit = hidden.iter().map(String::len).max().unwrap_or(0);
    let start = text.ceil_char_boundary(text.len().saturating_sub(limit));
    for (offset, _) in text[start..].char_indices() {
        let index = start + offset;
        let suffix = &text[index..];
        if suffix.chars().nth(3).is_none() {
            break;
        }
        if hidden.iter().any(|value| value.starts_with(suffix)) {
            text.truncate(index);
            text.push_str(psyche_masking::SECRET);
            break;
        }
    }
}
