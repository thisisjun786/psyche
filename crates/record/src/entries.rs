// SPDX-License-Identifier: AGPL-3.0-only
//! Typed entries share the session sequence with starts and launch receipts.
use crate::{Session, Store, StoreError, codec, erase::Copies};
use psys_types::events::Event;
use psys_types::*;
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
    // A reducer checkpoint alone settles a slot but proves no effect.
    results: HashMap<(RunId, u64), bool>,
    deferred: HashSet<String>,
    arrived: HashSet<MessageId>,
    placed: HashSet<MessageId>,
    unknown: Vec<(u64, String)>,
}
impl State {
    // Earlier writers settled by call ID alone. Recover the owning run
    // before validating a stored settlement. Live writes never use this.
    pub(super) fn restore_owner(&self, item: &mut Item) {
        if let Entry::ChildSettled(end) = &item.event
            && let Some(&(run, _)) = self.calls.get(&end.call_id)
        {
            item.run = run;
        }
    }

    pub(super) fn invalid_child_transition(&self, item: &Item) -> bool {
        match &item.event {
            // The live index is replaced on reuse and cleared on settlement.
            Entry::ChildStarted(start) => !self
                .calls
                .get(&start.call_id)
                .is_some_and(|&(run, act)| run == item.run && !self.completed(run, act)),
            Entry::Ended { .. } => self.children.as_ref().is_some_and(|c| c.has_open(item.run)),
            _ => false,
        }
    }

    pub(super) fn settled(&self) -> bool {
        self.pending.is_empty()
            && self.deferred.is_empty()
            && self.running.is_empty()
            && self.questions.len() == self.closed.len()
    }
    pub(super) fn completed(&self, run: RunId, id: u64) -> bool {
        self.results.contains_key(&(run, id))
    }

    pub(super) fn succeeded(&self, run: RunId, id: u64) -> bool {
        self.results.get(&(run, id)) == Some(&true)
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
        recovery_pending: bool,
    ) -> bool {
        self.visits += 1;
        if self.invalid_child_transition(item) {
            return false;
        }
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
                children.start_in(item.run, start.clone()).is_ok()
                    && self.running.insert(start.call_id.clone())
            }
            Entry::ChildSettled(end) => {
                let id = &end.call_id;
                if (!self.deferred.contains(id) && self.pending.front() != Some(id))
                    || children.settle_in(item.run, end.clone()).is_err()
                {
                    return false;
                }
                self.running.remove(id);
                self.approved.remove(id);
                if let Some(act) = self.calls.remove(id) {
                    self.results.insert(act, end.how == ChildHow::Done);
                }
                if !self.deferred.remove(id) {
                    self.pending.pop_front();
                }
                if end.how == ChildHow::Unknown {
                    self.unknown.push((item.seq, id.clone()));
                }
                true
            }
            Entry::Pending { id } => {
                if self.pending.front() != Some(id) || (!recovery_pending && !self.can_defer(id)) {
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
                gaps,
                ..
            }
            | Entry::LateTool {
                id,
                text,
                view,
                how,
                gaps,
                ..
            } => {
                if text.get(view.clone()).is_none()
                    || !output::valid_gaps(text, view, gaps)
                    || self.running.contains(id)
                {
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
                    self.results.insert(act, *how == How::Done);
                }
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
                s.cut < item.seq
                    && s.valid_views(prior, staged)
                    && !s.reason.is_empty()
                    && self
                        .unknown
                        .iter()
                        .take_while(|(seq, _)| *seq <= s.cut)
                        .all(|(_, id)| s.anchors.unknown_outcomes.contains(id))
            }
            Entry::ModelChanged { reason, .. } => !reason.is_empty(),
            Entry::Loop(Event::Result { id }) => {
                self.results.entry((item.run, *id)).or_insert(false);
                true
            }
            Entry::Withdrawn { source } => {
                self.fallen.insert(source.clone());
                true
            }
            Entry::RebuildProgress { target, upto, .. } => upto <= target && *target < item.seq,
            Entry::PlugFailed { plug, outlet, why } => {
                [plug, outlet, why].iter().all(|s| !s.trim().is_empty())
            }
            Entry::Loop(_) | Entry::Ended { .. } | Entry::Used(_) | Entry::Retrying { .. } => true,
        }
    }
}

/// The tool that `item` calls under this identifier.
impl<S: Store> Session<S> {
    /// Whether the last request can hold text that a withdrawal has changed.
    fn asked_before_sweep(&self) -> bool {
        let ready = |item: &Item| matches!(item.event, Entry::Loop(Event::Ready { .. }));
        let last = self.items.iter().rev().find(|item| ready(item));
        last.is_some_and(|item| item.seq <= self.swept)
    }
}

fn called<'a>(item: &'a Item, call: &str) -> Option<&'a str> {
    let Entry::Answer { answer, .. } = &item.event else {
        return None;
    };
    answer.blocks.iter().find_map(|block| match block {
        Block::Call { id, tool, .. } if id == call => Some(tool.as_str()),
        _ => None,
    })
}

#[derive(Clone, Copy)]
enum Append {
    Normal,
    Settle(u64),
    Rebuilt([u8; 32]),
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
    pub fn items(&self) -> Result<&[Item], StoreError> {
        Ok(&self.items)
    }

    /// Number of typed items visited by the journal validator since open.
    pub fn validation_visits(&self) -> usize {
        self.checked.visits
    }

    /// Return the requested item, including any conversion to a late result.
    pub async fn record(&mut self, event: Entry) -> Result<Item, StoreError> {
        self.record_at(self.now()?, event).await
    }

    /// One durable append, including any generated pending results.
    pub async fn record_batch(&mut self, events: Vec<Entry>) -> Result<Vec<Item>, StoreError> {
        self.record_batch_at(self.now()?, events).await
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
        self.write_batch(at, events, Append::Normal).await
    }

    /// Save a fresh handoff made from this session's withdrawal-checked view.
    /// The host must rebuild from surviving originals. Record the exact set of
    /// foreign omissions alongside the handoff, never as global withdrawals.
    pub async fn record_rebuilt(
        &mut self,
        view: &crate::RebuildView,
        summary: Shortened,
    ) -> Result<Item, StoreError> {
        if self.key() != &view.key || self.lines.len() != view.through {
            return Err(StoreError::Taken);
        }
        self.write_batch(
            self.now()?,
            vec![Entry::Shortened(summary)],
            Append::Rebuilt(view.omissions),
        )
        .await?
        .pop()
        .ok_or(codec::BAD)
    }

    /// Supply unknown outcomes for outstanding outward calls, excluding open
    /// permission questions. An empty list acknowledges a read-only tail.
    pub async fn settle_doubtful_tail(
        &mut self,
        events: Vec<Entry>,
    ) -> Result<Vec<Item>, StoreError> {
        let number = self.doubtful_tail.ok_or(codec::BAD)?;
        let batch = self
            .write_batch(self.now()?, events, Append::Settle(number))
            .await?;
        self.doubtful_tail = None;
        Ok(batch)
    }

    async fn write_batch(
        &mut self,
        at: At,
        events: Vec<Entry>,
        mode: Append,
    ) -> Result<Vec<Item>, StoreError> {
        if let Some(error) = &self.failed {
            return Err(error.clone());
        }
        if events.is_empty() && matches!(mode, Append::Normal) {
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
        // The filter that later items of this batch meet. The session takes it
        // over with the batch, so a refused message lifts no withdrawal.
        let mut restated = None;
        let offset = (self.offset_at)(at).filter(|n| (-1440..=1440).contains(n));
        for event in events {
            if let Entry::Withdrawn { source } = &event
                && !self.checked.fallen.contains(source)
            {
                added.push(source.clone());
            }
            if let Err(error) = self.prepare(
                (at, offset),
                event,
                (&mut batch, &mut lines),
                &mut restated,
                mode,
            ) {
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
        if let Append::Settle(number) = mode {
            lines.push(Json(json!({"settled_tail":number}).to_string()));
        }
        self.append_batch(lines).await?;
        if let Some(copies) = restated {
            self.erased.restate(copies);
        }
        self.items.extend_from_slice(&batch);
        Ok(batch)
    }
}

pub(super) fn now() -> Result<At, StoreError> {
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
        (at, offset): (At, Option<i32>),
        mut event: Entry,
        (batch, lines): (&mut Vec<Item>, &mut Vec<Json>),
        restated: &mut Option<Copies>,
        mode: Append,
    ) -> Result<(), StoreError> {
        let recovering = matches!(mode, Append::Settle(_));
        // New handoffs must name a real item in this journal or batch.
        // Keep older journals readable even if a fork omitted a checkpoint.
        if let Entry::Shortened(s) = &event {
            let previous =
                self.items
                    .iter()
                    .chain(batch.iter())
                    .rev()
                    .find_map(|i| match &i.event {
                        Entry::Shortened(old) => Some(old.cut),
                        _ => None,
                    });
            if previous.is_some_and(|old| old > s.cut)
                || ![self.items.as_slice(), batch.as_slice()]
                    .into_iter()
                    .any(|items| items.binary_search_by_key(&s.cut, |i| i.seq).is_ok())
            {
                return Err(StoreError::Damaged {
                    seq: self.lines.len() as u64 + batch.len() as u64 + 1,
                });
            }
        }
        event = match event {
            Entry::ToolResult {
                id,
                text,
                how,
                view,
                from,
                gaps,
                repeats,
                files,
            } if self.checked.deferred.contains(&id) => Entry::LateTool {
                id,
                text,
                how,
                view,
                from,
                gaps,
                repeats,
                files,
            },
            other => other,
        };
        let unbounded = matches!(&event,
            Entry::ToolResult { view, .. } | Entry::LateTool { view, .. }
            if *view == (0..usize::MAX));
        let base = self.lines.len() as u64 + 1;
        crate::text::prepare(&mut event).ok_or(StoreError::Damaged {
            seq: base + batch.len() as u64,
        })?;
        let own = self.erased.copies();
        if let Entry::Words(message) = &event
            && let Some(next) = restated.as_ref().unwrap_or(&own).after(&message.text)
        {
            *restated = Some(next);
        }
        restated.as_ref().unwrap_or(&own).scrub(&mut event);
        drop(own);
        if let Some(parent) = &self.parent_filter {
            parent.copies().scrub(&mut event);
        }
        let lost = |from: &[SourceRef]| {
            from.iter()
                .any(|source| self.checked.fallen.contains(source))
        };
        if let Entry::ToolResult { id, from, .. } | Entry::LateTool { id, from, .. } = &event {
            let call = [batch.as_slice(), self.items.as_slice()]
                .into_iter()
                .flat_map(|items| items.iter().rev())
                .find_map(|item| Some((item.seq, called(item, id)?)));
            // A sweep after the call can have changed what this result quotes.
            // No later sweep would find a slice of the text that is gone.
            if !from.is_empty() && (lost(from) || call.is_none_or(|(asked, _)| asked <= self.swept))
            {
                crate::erase::drop_quote(&mut event, |s| self.checked.fallen.contains(s));
            }
            // Bound the view last, when no filter moves any byte.
            if let Entry::ToolResult {
                text,
                how,
                view,
                gaps,
                repeats,
                ..
            }
            | Entry::LateTool {
                text,
                how,
                view,
                gaps,
                repeats,
                ..
            } = &mut event
            {
                if unbounded {
                    *view = psys_types::output::view(call.map(|(_, tool)| tool), *how, text);
                }
                output::fit_repeats(text, view, gaps, repeats);
            }
        }
        match &mut event {
            // The model read the text that a sweep has changed since, and can
            // search for a part of it.
            Entry::Answer { answer, .. } if self.asked_before_sweep() => {
                for block in &mut answer.blocks {
                    if let Block::Call { tool, args, .. } = block
                        && tool == psys_types::output::LOOK_BACK
                    {
                        args.0 = crate::MASKED_ARGUMENTS.into();
                    }
                }
            }
            Entry::Note(_, note) if lost(&note.from) => note.text.clear(),
            Entry::Shortened(s) => {
                s.notes.retain(|n| !lost(&n.from));
                if lost(&s.from) {
                    s.summary.clear();
                }
            }
            Entry::RebuildProgress { from, summary, .. } if lost(from) => summary.clear(),
            _ => {}
        }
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
                if !recovering && !self.checked.can_defer(id) {
                    return Err(StoreError::Damaged { seq: first });
                }
                push(Entry::Pending { id: id.clone() });
            }
        }
        push(event);
        for (index, item) in batch.iter().enumerate().skip(start) {
            let data = codec::encode(item)?;
            // A read preceding an unknown outcome need not have had a
            // question or a child start. Preserve that exception on replay.
            let recovery_pending = recovering && index + 1 < batch.len();
            if crate::text::check(&data["data"], item.seq).is_err()
                || codec::decode(&data).as_ref() != Ok(item)
                || !self.checked.check(
                    self.writer.key(),
                    item,
                    &self.items,
                    &batch[..index],
                    recovery_pending,
                )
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
            let mut line = json!({"item":data});
            if let Append::Rebuilt(omissions) = mode {
                line["summary_omissions"] = json!(omissions);
            }
            if let Some(minutes) = offset {
                line["utc_offset_min"] = json!(minutes);
            }
            if let Entry::Used(r) = &item.event
                && r.reset == Some(psys_types::Reset::Withdrawn)
                && let Some(through) = self.request_through
            {
                line["request_through"] = json!(through);
            }
            if matches!(item.event, Entry::Words(_)) {
                crate::arrival::encode(self.arrival, &mut line);
            }
            if recovery_pending {
                line["recovery_pending"] = json!(true);
            }
            lines.push(Json(line.to_string()));
        }
        Ok(())
    }
}

#[cfg(test)]
mod properties;
