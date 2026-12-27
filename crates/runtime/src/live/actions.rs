// SPDX-License-Identifier: MIT
use super::{driver::Driver, *};
use psyche_loop::{Do, Event as Input, Mark, State};
use psyche_outlets::outlets::Settled;
use psyche_types::{ActResult, Block, Call, Entry, How as Outcome, Item, QuestionWhy, Stop};
use std::collections::{BTreeMap, HashMap, HashSet};

#[path = "dispatch.rs"]
mod dispatch;

const HIDDEN_CALL: &str = "A hidden value was in the arguments, so the tool was not run.";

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

impl Driver {
    fn calls(&self) -> Result<Vec<(String, Call)>, Error> {
        let mut result = vec![];
        for item in self
            .session
            .items()?
            .iter()
            .filter(|i| i.run == self.session.run())
        {
            if let Entry::Answer { answer, .. } = &item.event
                && answer.end == Some(Stop::Calls)
            {
                for block in &answer.blocks {
                    if let Block::Call { id, tool, args, .. } = block {
                        let act = self
                            .run
                            .acts
                            .get(result.len())
                            .ok_or(Error::Invalid("incomplete call decision"))?
                            .0;
                        result.push((
                            id.clone(),
                            Call {
                                act,
                                tool: tool.clone(),
                                args: args.0.clone(),
                            },
                        ));
                    }
                }
            }
        }
        Ok(result)
    }
    pub(super) fn call(&self, a: Act) -> Result<(String, Call), Error> {
        self.calls()?
            .into_iter()
            .find(|(_, c)| c.act == a)
            .ok_or(Error::Invalid("missing call"))
    }
    pub(super) async fn finished(&mut self, act: Act, result: ActResult) -> Result<(), Error> {
        let unsure = matches!(
            result,
            ActResult::Unknown | ActResult::Stopped { gone: false, .. }
        );
        let entries = self.complete_slots(vec![(act, result)])?;
        if unsure
            && let Some(w) = &mut self.workers
            && !w.reconcile(&self.session, &[act]).await?
        {
            self.transition(Input::Stop, entries).await?;
            return Ok(());
        }
        self.transition(Input::Result { id: act.id }, entries).await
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
        for (id, call) in self.calls()? {
            let a = call.act;
            if let Some(result) = replies.remove(&a) {
                entries.push(result.into_entry(id));
                continue;
            }
            if let Some((_, how, text)) = denial.filter(|(act, _, _)| *act == a) {
                entries.push(Entry::ToolResult {
                    id,
                    how,
                    text: text.into(),
                    view: 0..usize::MAX,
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
                    if self.deferred(items, &id, a)? =>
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
                    id,
                    how,
                    text: if matches!(how, Outcome::Unknown | Outcome::Cut)
                        && let Some(text) = workers::cut_output(&self.session, a.id)
                    {
                        text
                    } else if how == Outcome::Blocked
                        && call.args == psyche_record::MASKED_ARGUMENTS
                    {
                        HIDDEN_CALL.into()
                    } else {
                        format!("{how:?}")
                    },
                    view: 0..usize::MAX,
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
            for (id, c) in self.calls()? {
                if matches!(
                    self.run.acts[c.act.id as usize].1,
                    Mark::Waiting | Mark::Answered | Mark::Handed
                ) && !self.deferred(items, &id, c.act)?
                {
                    ids.push(id);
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
