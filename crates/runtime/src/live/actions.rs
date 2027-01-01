// SPDX-License-Identifier: AGPL-3.0-only
use super::{driver::Driver, *};
use psys_loop::{Do, Event as Input, Mark, State};
use psys_outlets::outlets::Settled;
use psys_types::{ActResult, Block, Call, Entry, How as Outcome, Item, QuestionWhy, Stop};
use std::collections::{BTreeMap, HashMap, HashSet};

#[path = "dispatch.rs"]
mod dispatch;

// No plug can have this name, since a plug's name is lower case.
pub(super) const RUNNING: &str = "Icarus";

// A provider ID identifies only the currently unanswered proposal. A late
// result can finish an older answer after a newer one has been recorded.
fn completed_answers(items: &[Item], run: RunId) -> Vec<Vec<Settled>> {
    let mut open = HashMap::new();
    let mut batches = Vec::new();
    let mut ready = 0;
    for item in items.iter().filter(|i| i.run == run) {
        match &item.event {
            Entry::Answer { answer, .. } if answer.end == Some(Stop::Calls) => {
                let mut slots = Vec::new();
                for block in &answer.blocks {
                    if let Block::Call { id, tool, .. } = block {
                        open.insert(id, (batches.len(), slots.len()));
                        slots.push((tool, None));
                    }
                }
                batches.push((0, slots));
            }
            Entry::ToolResult { id, how, .. } | Entry::LateTool { id, how, .. } => {
                if let Some((batch, slot)) = open.remove(id) {
                    let (last, slots) = &mut batches[batch];
                    slots[slot].1 = Some(*how);
                    *last = item.seq;
                }
            }
            Entry::ChildSettled(end) => {
                if let Some((batch, slot)) = open.remove(&end.call_id) {
                    let (last, slots) = &mut batches[batch];
                    slots[slot].1 = Some(events::child_outcome(end.how));
                    *last = item.seq;
                }
            }
            Entry::Loop(Input::Ready { .. }) => ready = item.seq,
            _ => {}
        }
    }
    batches
        .into_iter()
        .filter(|(last, _)| *last > ready)
        .filter_map(|(_, slots)| {
            slots
                .into_iter()
                .map(|(tool, how)| {
                    Some(Settled {
                        tool: tool.clone(),
                        how: how?,
                    })
                })
                .collect::<Option<Vec<_>>>()
        })
        .collect()
}

/// A call as the journal holds it. Copy one only to act on it.
struct Proposed<'a> {
    id: &'a str,
    act: Act,
    tool: &'a str,
    args: &'a str,
}

impl Proposed<'_> {
    fn call(&self) -> Call {
        Call {
            act: self.act,
            tool: self.tool.into(),
            args: self.args.into(),
        }
    }
}

impl Driver {
    /// This run's calls in the order in which they were proposed.
    fn calls(&self) -> Result<impl Iterator<Item = Result<Proposed<'_>, Error>>, Error> {
        let run = self.session.run();
        let proposed = self
            .session
            .items()?
            .iter()
            .filter(move |i| i.run == run)
            .filter_map(|i| match &i.event {
                Entry::Answer { answer, .. } if answer.end == Some(Stop::Calls) => {
                    Some(&answer.blocks)
                }
                _ => None,
            })
            .flatten()
            .filter_map(|block| match block {
                Block::Call { id, tool, args, .. } => Some((id, tool, args)),
                _ => None,
            });
        Ok(proposed.enumerate().map(|(index, (id, tool, args))| {
            let (act, _) = self
                .run
                .acts
                .get(index)
                .ok_or(Error::Invalid("incomplete call decision"))?;
            Ok(Proposed {
                id,
                act: *act,
                tool,
                args: &args.0,
            })
        }))
    }
    pub(super) fn call(&self, a: Act) -> Result<(String, Call), Error> {
        for proposed in self.calls()? {
            let proposed = proposed?;
            if proposed.act == a {
                return Ok((proposed.id.into(), proposed.call()));
            }
        }
        Err(Error::Invalid("missing call"))
    }
    fn refusal_reason(&self, act: Act) -> String {
        let cause = self
            .refused
            .get(&act.id)
            .copied()
            .unwrap_or(stream::WITHHELD);
        format!(
            "This call was refused ({cause}). The tool was not run. Fix the arguments and retry."
        )
    }

    pub(super) async fn finished(&mut self, act: Act, result: ActResult) -> Result<(), Error> {
        let unsure = matches!(
            result,
            ActResult::Unknown | ActResult::Stopped { gone: false, .. }
        );
        let mut replies = vec![(act, result)];
        let hold = self.keep_files(&mut replies).await?;
        let entries = self.complete_slots(replies)?;
        if unsure
            && let Some(w) = &mut self.workers
            && !w.reconcile(&self.session, &[act]).await?
        {
            self.transition(Input::Stop, entries).await?;
            return Ok(());
        }
        self.transition(Input::Result { id: act.id }, entries)
            .await?;
        if let Some(hold) = hold {
            hold.commit();
        }
        Ok(())
    }

    /// Outward acts whose outcome was recorded as unknown since the last look.
    pub(super) fn uncertain_acts(&mut self) -> Result<Vec<(String, Call)>, Error> {
        let items = self.session.items()?;
        let latest = items.last().map_or(0, |i| i.seq);
        let unknown = |i: &Item| {
            matches!(
                i.event,
                Entry::ToolResult {
                    how: Outcome::Unknown,
                    ..
                } | Entry::LateTool {
                    how: Outcome::Unknown,
                    ..
                }
            )
        };
        let mut found = Vec::new();
        if items
            .iter()
            .rev()
            .take_while(|i| i.seq > self.told)
            .any(unknown)
        {
            let mut calls = self.calls()?;
            // A provider can reuse an ID once its call has a result.
            let mut open = HashMap::new();
            for item in items.iter().filter(|i| i.run == self.session.run()) {
                match &item.event {
                    Entry::Answer { answer, .. } if answer.end == Some(Stop::Calls) => {
                        let count = answer
                            .blocks
                            .iter()
                            .filter(|b| matches!(b, Block::Call { .. }))
                            .count();
                        for call in calls.by_ref().take(count) {
                            let call = call?;
                            open.insert(call.id, call);
                        }
                    }
                    Entry::ToolResult { id, .. } | Entry::LateTool { id, .. } => {
                        if let Some(call) = open.remove(id.as_str())
                            && unknown(item)
                            && item.seq > self.told
                            && call.act.kind == Kind::Outward
                        {
                            found.push((id.clone(), call.call()));
                        }
                    }
                    _ => {}
                }
            }
        }
        self.told = latest;
        Ok(found)
    }

    /// The list of children at work, if a person has just spoken over them.
    pub(super) fn running_children(&self) -> Result<Option<Entry>, Error> {
        // A handed child stays so across a restart, unlike its task.
        if !self.run.acts.iter().any(|(_, m)| *m == Mark::Handed) {
            return Ok(None);
        }
        let items = self.session.items()?;
        let spoken = items
            .iter()
            .rev()
            .filter(|i| i.run == self.session.run())
            .take_while(|i| !matches!(i.event, Entry::Loop(Input::Ready { .. })))
            .filter_map(|i| match i.event {
                Entry::Placed(id) => Some(id),
                _ => None,
            })
            .any(|id| {
                items.iter().any(|i| {
                    matches!(&i.event, Entry::Words(m)
                        if m.id == id && m.delivery == Delivery::Immediate)
                })
            });
        if !spoken {
            return Ok(None);
        }
        let mut lines = Vec::new();
        // Calls come in the order in which they were proposed.
        for call in self.calls()? {
            let call = call?;
            if self.run.acts[call.act.id as usize].1 != Mark::Handed {
                continue;
            }
            if call.tool == crate::CODE_TOOL {
                lines.push(format!("\n- {} (call {:?})", call.tool, call.id));
            } else if call.tool == delegation::NAME
                && let Some(task) = crate::children::WorkerSpec::parse(call.args)
            {
                // Quoted, a name cannot add a line. The task itself stays out:
                // it may repeat words that the person withdraws later.
                lines.push(format!("\n- {:?} (call {:?})", task.name, call.id));
            }
        }
        Ok((!lines.is_empty()).then(|| {
            Entry::Note(
                RUNNING.into(),
                Note {
                    text: format!(
                        "Child work still running. Each result arrives later as a message:{}",
                        lines.concat()
                    ),
                    from: vec![],
                    seen: psys_types::Seen::ModelOnly,
                },
            )
        }))
    }

    pub(super) async fn after_entries(&mut self) -> Result<Vec<Entry>, Error> {
        let mut entries = Vec::new();
        for settled in completed_answers(self.session.items()?, self.session.run()) {
            entries.extend(self.outlets().after_entries(settled).await?);
        }
        Ok(entries)
    }
    pub(super) fn complete_slots(
        &self,
        replies: Vec<(Act, ActResult)>,
    ) -> Result<Vec<Entry>, Error> {
        self.ordered_slots(replies, None)
    }

    // Recovery judges approved calls before older proposals. A denial can
    // wait behind an unresolved slot: its reducer input survives a restart.
    // Worker replies, in contrast, must be recorded with their reducer input.
    fn ordered_slots(
        &self,
        replies: Vec<(Act, ActResult)>,
        denial: Option<(Act, Outcome, &str)>,
    ) -> Result<Vec<Entry>, Error> {
        let mut replies: HashMap<_, _> = replies.into_iter().collect();
        let items = self.session.items()?;
        let mut entries = vec![];
        let mut questions = BTreeMap::new();
        let mut uncertain = HashSet::new();
        for item in items.iter().filter(|i| i.run == self.session.run()) {
            match &item.event {
                Entry::Question { id, call, why, .. } => {
                    questions.insert(*id, (call.act, *why));
                }
                Entry::QuestionClosed { id, yes } => {
                    if let Some((act, QuestionWhy::Unknown)) = questions.remove(id)
                        && !yes
                    {
                        uncertain.insert(act);
                    }
                }
                _ => {}
            }
        }
        if self.run.state == State::Ended {
            for (&id, &(act, why)) in &questions {
                entries.push(Entry::QuestionClosed { id, yes: false });
                if why == QuestionWhy::Unknown {
                    uncertain.insert(act);
                }
            }
        }
        for call in self.calls()? {
            let call = call?;
            let (id, a) = (call.id, call.act);
            if let Some(result) = replies.remove(&a) {
                let mut entry = result.into_entry(id.into());
                if let Some(workers) = &self.workers {
                    outline::leave_out(&mut entry, workers.left_out(a));
                }
                entries.push(entry);
                continue;
            }
            if let Some((_, how, text)) = denial.filter(|(act, _, _)| *act == a) {
                entries.push(Entry::ToolResult {
                    id: id.into(),
                    how,
                    text: text.into(),
                    view: 0..usize::MAX,
                    from: vec![],
                    gaps: Vec::new(),
                    repeats: Vec::new(),
                    files: Vec::new(),
                });
                continue;
            }
            let mark = self.run.acts[a.id as usize].1;
            let how = match mark {
                Mark::Blocked if uncertain.contains(&a) => Outcome::Unknown,
                Mark::Blocked => Outcome::Blocked,
                Mark::Cut => Outcome::Cut,
                Mark::Unknown => Outcome::Unknown,
                // Recovery can return a deferred call to Proposed after a later
                // sibling was approved. Its placeholder already keeps the order.
                Mark::Started(_) | Mark::Ready(_) | Mark::Proposed
                    if self.deferred(items, id, a)? =>
                {
                    continue;
                }
                Mark::Started(_) | Mark::Ready(_) | Mark::Proposed => break,
                // After a crash Ask may be durable before AskPerson has
                // written the question that permits a Pending placeholder.
                Mark::Waiting if !questions.values().any(|(act, _)| *act == a) => break,
                Mark::Answered | Mark::Waiting | Mark::Handed | Mark::Done => continue,
            };
            let proposal = self
                .session
                .proposed(self.session.run(), a.id)
                .ok_or(Error::Invalid("missing proposal"))?;
            let recorded = items
                .iter()
                .rev()
                .take_while(|i| i.seq > proposal)
                .any(|i| {
                    match &i.event {
                        Entry::ToolResult { id: other, .. } | Entry::LateTool { id: other, .. } => {
                            *other == id
                        }
                        // Only ChildSettled can fill a started child's slot.
                        Entry::ChildStarted(start) => start.call_id == id,
                        _ => false,
                    }
                });
            if !recorded {
                entries.push(Entry::ToolResult {
                    id: id.into(),
                    how,
                    text: if matches!(how, Outcome::Unknown | Outcome::Cut)
                        && let Some(text) = workers::cut_output(&self.session, a.id)
                    {
                        text
                    } else if how == Outcome::Blocked
                        && call.args == psys_session_journal::MASKED_ARGUMENTS
                    {
                        self.refusal_reason(a)
                    } else {
                        format!("{how:?}")
                    },
                    view: 0..usize::MAX,
                    from: vec![],
                    gaps: Vec::new(),
                    repeats: Vec::new(),
                    files: Vec::new(),
                });
            }
        }
        if !replies.is_empty() {
            return Err(Error::Invalid("result before earlier sibling"));
        }
        Ok(entries)
    }
    // Providers may reuse a call ID, so only a placeholder after this
    // proposal belongs to it.
    fn deferred(&self, items: &[Item], id: &str, act: Act) -> Result<bool, Error> {
        let proposal = self
            .session
            .proposed(self.session.run(), act.id)
            .ok_or(Error::Invalid("missing proposal"))?;
        Ok(items.iter().any(|i| {
            i.seq > proposal && matches!(&i.event, Entry::Pending { id: other } if other == id)
        }))
    }
    pub(super) async fn settled(&mut self) -> Result<(), Error> {
        let entries = self.complete_slots(vec![])?;
        self.session.record_batch(entries).await?;
        Ok(())
    }
    pub(super) async fn pending_slots(&mut self) -> Result<(), Error> {
        // PowerOn may queue Prepare before reissuing AskPerson. A missing
        // question must be durable before the journal can defer its call.
        while matches!(self.queue.front(), Some(Do::AskPerson(_))) {
            if let Some(effect) = self.queue.pop_front() {
                self.action(effect).await?;
            }
        }
        self.settled().await?;
        let pending = {
            let items = self.session.items()?;
            let mut ids = Vec::new();
            for c in self.calls()? {
                let c = c?;
                if matches!(
                    self.run.acts[c.act.id as usize].1,
                    Mark::Waiting | Mark::Answered | Mark::Handed
                ) && !self.deferred(items, c.id, c.act)?
                {
                    ids.push(c.id.to_owned());
                }
            }
            ids
        };
        for id in pending {
            self.session.record(Entry::Pending { id }).await?;
        }
        Ok(())
    }
    pub(super) async fn take_back(&mut self, id: MessageId) -> Result<Status, Error> {
        if self.run.reading == Some(id)
            || !self.run.unread.iter().any(|(m, _)| *m == id)
            || self
                .session
                .items()?
                .iter()
                .any(|i| i.event == Entry::Placed(id))
        {
            return Ok(Status::Late);
        }
        self.session.note(&format!("take-back {}", id.0)).await?;
        self.run.unread.retain(|(m, _)| *m != id);
        Ok(Status::Taken)
    }
}
