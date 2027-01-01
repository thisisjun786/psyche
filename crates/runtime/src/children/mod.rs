// SPDX-License-Identifier: AGPL-3.0-only
#![doc = include_str!("README.md")]
#![forbid(unsafe_code)]

mod calls;
mod grant;
pub(crate) mod receipt;
pub(crate) mod script;
pub(crate) mod spec;
pub mod worker;
use calls::Calls;
use psys_outlets::outlets::{ChildEnded, ChildIn, Outlet};
use psys_types::events::Event;
use psys_types::*;
pub use receipt::{WorkerAct, WorkerReceipt, WorkerUsage};
pub use script::{CODE_TOOL, code_tool};
pub use spec::{
    ChildConnection, ChildConnections, ChildModel, MAX_CHILD_NAME, WorkerMode, WorkerModel,
    WorkerSpec, delegate_tool,
};
use std::collections::HashSet;
use std::io;

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

fn history_error(error: ChildError) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("child history: {error:?}"),
    )
}

#[derive(Debug, Eq, PartialEq)]
#[must_use]
pub enum Action {
    Run(ChildStarted),
    /// Reap survivors before recording the child's terminal entry.
    Stop(ChildStarted),
    /// The confirmed, possibly masked receipt returned by record.
    Delivered(ChildSettled),
}

/// A projection of a locked parent and one run. `ChildHistory` owns the
/// session-wide uniqueness, grant and parent/child identity checks.
pub struct Children {
    run: RunId,
    grant: ChildGrant,
    roots: grant::Roots,
    history: ChildHistory,
    calls: Calls,
    cancelled: HashSet<String>,
    stopped: HashSet<RunId>,
    unsure: bool,
}

impl Children {
    pub fn replay(parent: &SessionKey, run: RunId, items: &[Item]) -> io::Result<Self> {
        let Some((
            Item {
                seq: 1,
                event: Entry::Opened(open),
                ..
            },
            rest,
        )) = items.split_first()
        else {
            return Err(invalid("missing parent opening"));
        };
        if parent.name.trim().is_empty() || open.affinity.owner != parent.owner {
            return Err(invalid("invalid parent identity"));
        }
        grant::validate(&open.grant)?;
        let mut book = Self {
            run,
            grant: open.grant.clone(),
            roots: grant::Roots::default(),
            history: ChildHistory::new(parent.clone(), open.grant.clone()),
            calls: Calls::default(),
            cancelled: HashSet::new(),
            stopped: HashSet::new(),
            unsure: false,
        };
        let mut previous = 1;
        for item in rest {
            if item.seq <= previous {
                return Err(invalid("out of order journal"));
            }
            previous = item.seq;
            match &item.event {
                Entry::Opened(_) => return Err(invalid("duplicate opening")),
                Entry::Answer { answer, .. } => {
                    book.calls.answer(item.run, item.seq, answer)?;
                }
                Entry::ChildStarted(start) => book.register(item.run, start)?,
                Entry::Pending { id } => book.calls.defer(item.run, id)?,
                Entry::ToolResult { id, .. } | Entry::LateTool { id, .. } => {
                    if book.history.pending().any(|s| s.call_id == *id) {
                        return Err(invalid("tool result for running child"));
                    }
                    book.calls.finish(
                        item.run,
                        id,
                        matches!(item.event, Entry::LateTool { .. }),
                    )?;
                }
                Entry::ChildSettled(end) => {
                    if book.stopped.contains(&item.run)
                        && (!end.result.is_empty()
                            || !matches!(end.how, ChildHow::Cut | ChildHow::Unknown))
                    {
                        return Err(invalid("late result after stop"));
                    }
                    book.calls.finish(
                        item.run,
                        &end.call_id,
                        book.calls.slot(&end.call_id).is_none(),
                    )?;
                    book.history
                        .settle_in(item.run, end.clone())
                        .map_err(history_error)?;
                }
                Entry::Ended { .. } if book.history.has_open(item.run) => {
                    return Err(invalid("run ended with unsettled children"));
                }
                Entry::Loop(Event::Stop) => {
                    book.stopped.insert(item.run);
                }
                _ => {}
            }
        }
        Ok(book)
    }

    pub fn pending(&self) -> impl Iterator<Item = &ChildStarted> {
        self.history.pending_in(self.run)
    }

    pub fn stopped(&self) -> bool {
        self.stopped.contains(&self.run)
    }

    fn ready(&self) -> io::Result<()> {
        if self.unsure {
            Err(invalid("reopen both sessions after uncertain append"))
        } else {
            Ok(())
        }
    }

    fn active(&self, id: &str) -> io::Result<&ChildStarted> {
        self.ready()?;
        self.pending()
            .find(|s| s.call_id == id)
            .ok_or_else(|| invalid("unknown or settled call"))
    }

    fn register(&mut self, run: RunId, start: &ChildStarted) -> io::Result<()> {
        if self.stopped.contains(&run) {
            return Err(invalid("start after stop"));
        }
        self.calls.check_start(run, &start.call_id)?;
        grant::validate(&start.grant)?;
        self.history
            .start_in(run, start.clone())
            .map_err(history_error)
    }

    fn round(&self, id: &str) -> io::Result<u64> {
        self.history
            .round(id)
            .ok_or_else(|| invalid("unknown call"))
    }

    // A failed callback, including unwind, fences this projection. The host
    // must return the actual record item, since result masking occurs there.
    fn write(
        &mut self,
        event: Entry,
        append: impl FnOnce(Entry) -> io::Result<Item>,
    ) -> io::Result<Entry> {
        self.ready()?;
        self.unsure = true;
        let saved = append(event.clone())?;
        let matches = match (&event, &saved.event) {
            (Entry::ChildSettled(a), Entry::ChildSettled(b)) => {
                a.call_id == b.call_id && a.how == b.how
            }
            _ => event == saved.event,
        };
        if saved.run != self.run || !matches {
            return Err(invalid("record returned a different entry"));
        }
        self.unsure = false;
        Ok(saved.event)
    }

    /// The host has already checked the gate and owns the matching Begun.
    pub fn start(
        &mut self,
        start: ChildStarted,
        append: impl FnOnce(Entry) -> io::Result<Item>,
    ) -> io::Result<()> {
        self.ready()?;
        self.roots.check(&self.grant, &start.grant)?;
        self.register(self.run, &start)?;
        self.write(Entry::ChildStarted(start), append)?;
        Ok(())
    }

    /// Stop this parent run. Signal every outstanding token, even on sync failure.
    pub fn stop(
        &mut self,
        append: impl FnOnce(Entry) -> io::Result<Item>,
        signal: impl FnMut(&ChildStarted),
    ) -> io::Result<()> {
        let status = if self.stopped() {
            self.ready()
        } else {
            self.write(Entry::Loop(Event::Stop), append).map(|_| {
                self.stopped.insert(self.run);
            })
        };
        self.pending().for_each(signal);
        status
    }

    /// Cancel just one initialized child through its own locked run journal.
    pub fn cancel(
        &mut self,
        id: &str,
        key: &SessionKey,
        items: &[Item],
        append_child: impl FnOnce(Entry) -> io::Result<Item>,
        signal: impl FnOnce(&ChildStarted),
    ) -> io::Result<()> {
        let start = self.active(id)?.clone();
        let round = self.round(id)?;
        let (journal, stopped) = child_journal(items, round)?;
        if !matches!(
            self.history
                .revive(id, key, journal)
                .map_err(history_error)?,
            ChildRevival::Resume(_)
        ) {
            return Err(invalid("cancellation requires an open, unfinished child"));
        }
        let status = if stopped {
            Ok(())
        } else {
            self.unsure = true;
            append_child(Entry::Loop(Event::Stop)).and_then(|item| {
                if item.run.0 != items[0].run.0 + round || item.event != Entry::Loop(Event::Stop) {
                    return Err(invalid("wrong cancellation receipt"));
                }
                self.unsure = false;
                Ok(())
            })
        };
        self.cancelled.insert(id.into());
        signal(&start);
        status
    }

    /// Explicitly fill the outstanding child slots before a conversation boundary.
    /// The record layer fills earlier slots automatically for later tool results.
    pub fn advance(&mut self, mut append: impl FnMut(Entry) -> io::Result<Item>) -> io::Result<()> {
        self.ready()?;
        // Permission decisions determine start order. Only the provider
        // result slots must follow the order of the original calls.
        let mut slots: Vec<_> = self
            .pending()
            .filter_map(|s| Some((self.calls.slot(&s.call_id)?, s.call_id.clone())))
            .collect();
        slots.sort_unstable_by_key(|(position, _)| *position);
        for (_, id) in slots {
            self.write(Entry::Pending { id: id.clone() }, &mut append)?;
            self.calls.defer(self.run, &id)?;
        }
        Ok(())
    }

    /// Pass the current items of the locked child. Only a confirmed empty
    /// session permits initialization. The callback must sync its Opening.
    pub fn revive(
        &mut self,
        id: &str,
        key: &SessionKey,
        items: &[Item],
        init: impl FnOnce(ChildFirst) -> io::Result<Item>,
        append: impl FnOnce(Entry) -> io::Result<Item>,
    ) -> io::Result<Action> {
        let start = self.active(id)?.clone();
        let (journal, stopped) = child_journal(items, self.round(id)?)?;
        let cancelled = self.stopped() || stopped || self.cancelled.contains(id);
        match self
            .history
            .revive(id, key, journal)
            .map_err(history_error)?
        {
            ChildRevival::Launch(_, first) => {
                if !cancelled {
                    self.roots.check(&self.grant, &start.grant)?;
                }
                self.unsure = true;
                let saved = init(first)?;
                let (opened, _) = child_journal(std::slice::from_ref(&saved), 0)?;
                if !matches!(
                    self.history
                        .revive(id, key, opened)
                        .map_err(history_error)?,
                    ChildRevival::Resume(_)
                ) {
                    return Err(invalid("missing child opening"));
                }
                self.unsure = false;
            }
            ChildRevival::Resume(_) => {}
            ChildRevival::Settled(_) => return Err(invalid("already settled")),
            ChildRevival::Settle(mut receipt) => {
                if cancelled {
                    if receipt.how != ChildHow::Unknown {
                        receipt.how = ChildHow::Cut;
                    }
                    receipt.result.clear();
                }
                let Entry::ChildSettled(saved) =
                    self.write(Entry::ChildSettled(receipt), append)?
                else {
                    return Err(invalid("missing settlement"));
                };
                // Session::record atomically inserted Pending for all preceding
                // open calls. A late result has no slot in the current answer.
                self.calls.recorded_settlement(self.run, id)?;
                self.history
                    .settle_in(self.run, saved.clone())
                    .map_err(history_error)?;
                self.cancelled.remove(id);
                return Ok(Action::Delivered(saved));
            }
        }
        if cancelled {
            Ok(Action::Stop(start))
        } else {
            self.roots.check(&self.grant, &start.grant)?;
            Ok(Action::Run(start))
        }
    }
}

/// The part of a child's journal that belongs to one call. `round` counts the
/// calls it served before, each of which has a run of its own.
fn child_journal(items: &[Item], round: u64) -> io::Result<(ChildJournal<'_>, bool)> {
    let Some((opening, rest)) = items.split_first() else {
        return Ok((ChildJournal::Empty, false));
    };
    let Entry::Opened(open) = &opening.event else {
        return Err(invalid("missing child header"));
    };
    let first = open
        .parent
        .as_ref()
        .ok_or_else(|| invalid("not a delegated child"))?;
    if opening.seq != 1
        || first.parent.owner != open.affinity.owner
        || first.grant != open.grant
        || open
            .tools
            .iter()
            .any(|tool| !first.grant.tools.contains(&tool.name))
    {
        return Err(invalid("child opening exceeds delegation"));
    }
    let last = RunId(opening.run.0.saturating_add(round));
    let mut run = opening.run;
    let mut stopped = false;
    let mut previous = opening.seq;
    let mut journal = ChildJournal::Running(first);
    for item in rest {
        // The next call waits for the end of the one before it.
        if item.run != run
            && run < last
            && item.run.0 == run.0 + 1
            && matches!(journal, ChildJournal::Ended(..))
        {
            run = item.run;
            stopped = false;
            journal = ChildJournal::Running(first);
        }
        if item.seq <= previous
            || item.run != run
            // A plug is told only of what is already on record, so its failure can follow the end.
            || matches!(journal, ChildJournal::Ended(..))
                && !matches!(item.event, Entry::PlugFailed { .. })
        {
            return Err(invalid("unexpected entry in delegated run"));
        }
        previous = item.seq;
        match &item.event {
            Entry::Opened(_) => return Err(invalid("duplicate child opening")),
            Entry::Loop(Event::Stop) => stopped = true,
            Entry::Ended { why, answer } => {
                let how = match why.as_str() {
                    "done" => ChildHow::Done,
                    "failed" => ChildHow::Failed,
                    "blocked" => ChildHow::Blocked,
                    "cut" => ChildHow::Cut,
                    "unknown" => ChildHow::Unknown,
                    _ => return Err(invalid("unrecognized child terminal reason")),
                };
                journal = ChildJournal::Ended(first, how, answer.as_deref().unwrap_or_default());
            }
            _ => {}
        }
    }
    if run != last {
        // The parent recorded the call and the child has not read it yet. Never
        // take the end of its earlier work for the answer.
        if run.0 + 1 != last.0 || !matches!(journal, ChildJournal::Ended(..)) {
            return Err(invalid("delegated run without its predecessor"));
        }
        return Ok((ChildJournal::Running(first), false));
    }
    Ok((journal, stopped))
}

impl Action {
    /// The runtime may enqueue this lossy outlet only on fresh delivery.
    pub fn notification(
        &self,
        parent: &SessionKey,
        start: &ChildStarted,
    ) -> Option<<ChildEnded as Outlet>::In> {
        let Self::Delivered(end) = self else {
            return None;
        };
        if end.call_id != start.call_id || parent.owner != start.child.owner {
            return None;
        }
        Some(ChildIn {
            owner: parent.owner.clone(),
            parent: parent.name.clone(),
            child: start.child.name.clone(),
            how: match end.how {
                ChildHow::Done => How::Done,
                ChildHow::Failed => How::Failed,
                ChildHow::Blocked => How::Blocked,
                ChildHow::Cut => How::Cut,
                ChildHow::Unknown => How::Unknown,
            },
            carry: start.carry.clone(),
        })
    }
}

#[cfg(test)]
mod tests;
