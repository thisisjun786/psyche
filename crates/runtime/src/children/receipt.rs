// SPDX-License-Identifier: AGPL-3.0-only
//! What one worker did, read from the two journals that already record it.
//! Nothing here is stored again, so a receipt cannot disagree with them.
use super::{WorkerSpec, script::CODE_TOOL};
use crate::live::{TaskEnds, task_detached, task_started};
use psys_types::{
    Block, ChildGrant, ChildHow, ChildStarted, Entry, How, Item, Receipt, SessionKey,
};
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkerReceipt {
    /// The request as the parent recorded it. `None` if it was withdrawn.
    pub spec: Option<WorkerSpec>,
    pub worker: SessionKey,
    /// What the worker could use, after every restriction.
    pub grant: ChildGrant,
    /// `None` while the worker has not settled.
    pub how: Option<ChildHow>,
    /// The answer the parent received. Empty until it settles.
    pub summary: String,
    /// The model the worker opened with.
    pub model: Option<String>,
    pub usage: WorkerUsage,
    /// The worker's tool calls in the order their results were recorded.
    pub evidence: Vec<WorkerAct>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkerUsage {
    pub calls: u64,
    pub input: u64,
    pub cache_read: u64,
    pub cache_written: u64,
    pub output: u64,
    /// Calls whose provider left out a count. The totals are then a minimum.
    pub incomplete: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkerAct {
    pub tool: String,
    /// For a command in the background this is how it ended, or `Unknown` while
    /// the worker's journal does not tell.
    pub how: How,
}

impl WorkerUsage {
    fn add(&mut self, receipt: &Receipt) {
        // The provider declined this one before producing output.
        if receipt.rejected {
            return;
        }
        self.calls += 1;
        self.incomplete += u64::from(receipt.plain.is_none() || receipt.output.is_none());
        for (total, count) in [
            (&mut self.input, receipt.plain),
            (&mut self.cache_read, receipt.read),
            (&mut self.cache_written, receipt.written),
            (&mut self.output, receipt.output),
        ] {
            *total = total.saturating_add(count.unwrap_or_default());
        }
    }
}

fn called<'a>(items: &'a [Item], id: &str) -> Option<(&'a str, &'a str)> {
    proposal(items, id).map(|(_, tool, args)| (tool, args))
}

/// The newest call with this ID: where it was proposed, its tool and arguments.
fn proposal<'a>(items: &'a [Item], id: &str) -> Option<(usize, &'a str, &'a str)> {
    items.iter().enumerate().rev().find_map(|(index, item)| {
        let Entry::Answer { answer, .. } = &item.event else {
            return None;
        };
        answer.blocks.iter().find_map(|block| match block {
            Block::Call {
                id: call,
                tool,
                args,
                ..
            } if call == id => Some((index, tool.as_str(), args.0.as_str())),
            _ => None,
        })
    })
}

/// Whether this child session runs a program instead of a delegated task.
pub(crate) fn runs_code(parent: &[Item], start: &ChildStarted) -> bool {
    let at = parent
        .iter()
        .rposition(|item| matches!(&item.event, Entry::ChildStarted(s) if s == start))
        .unwrap_or(parent.len());
    called(&parent[..at], &start.call_id).is_some_and(|(tool, _)| tool == CODE_TOOL)
}

/// One call that a child served, as the parent recorded it.
pub(crate) struct Served<'a> {
    pub start: &'a ChildStarted,
    /// The sequence of the start.
    pub seq: u64,
    /// `None` if the call was withdrawn.
    pub spec: Option<WorkerSpec>,
    /// What the parent had on record when it proposed the call.
    pub context: &'a [Item],
    /// `None` while the child works on it.
    pub how: Option<ChildHow>,
}

/// Every call that started or continued a child, in start order.
pub(crate) fn served(parent: &[Item]) -> Vec<Served<'_>> {
    let mut all: Vec<Served<'_>> = Vec::new();
    for (at, item) in parent.iter().enumerate() {
        match &item.event {
            Entry::ChildStarted(start) => {
                let call = proposal(&parent[..at], &start.call_id);
                all.push(Served {
                    start,
                    seq: item.seq,
                    spec: call.and_then(|(_, _, args)| WorkerSpec::parse(args)),
                    context: &parent[..call.map_or(at, |(index, ..)| index)],
                    how: None,
                });
            }
            // Only the newest start can own a reused call ID.
            Entry::ChildSettled(end) => {
                if let Some(call) = all.iter_mut().rfind(|c| c.start.call_id == end.call_id) {
                    call.how = Some(end.how);
                }
            }
            _ => {}
        }
    }
    all
}

/// The calls of the child that `who` names, by its session or by the newest
/// name a call gave it.
pub(crate) fn find<'a>(parent: &'a [Item], who: &str) -> Vec<Served<'a>> {
    let mut all = served(parent);
    // A program has ended for good.
    all.retain(|call| !runs_code(parent, call.start));
    let named = |call: &Served<'_>| call.spec.as_ref().is_some_and(|spec| spec.name == who);
    let child = all
        .iter()
        .find(|call| call.start.child.name == who)
        .or_else(|| all.iter().rfind(|call| named(call)))
        .map(|call| &call.start.child);
    if let Some(child) = child {
        all.retain(|call| call.start.child == *child);
        all
    } else {
        Vec::new()
    }
}

impl WorkerReceipt {
    /// The workers this session started, in start order, each with the sequence
    /// of its start. A continued worker appears once for each call.
    /// A program that called tools is not a worker.
    pub fn started(parent: &[Item]) -> impl Iterator<Item = (u64, &ChildStarted)> {
        parent.iter().filter_map(|item| match &item.event {
            Entry::ChildStarted(start) if !runs_code(parent, start) => Some((item.seq, start)),
            _ => None,
        })
    }

    /// Pass one pair from [`Self::started`]. `worker` holds the entries of the
    /// session named by `start.child`. It is empty if the parent stopped before
    /// that session opened.
    pub fn read(parent: &[Item], (seq, start): (u64, &ChildStarted), worker: &[Item]) -> Self {
        // A later answer may reuse a settled call ID, with another child or to
        // continue this one. Only the sequence tells two equal starts apart.
        let at = parent
            .iter()
            .position(|item| item.seq == seq)
            .unwrap_or(parent.len());
        let (before, after) = parent.split_at(at);
        let end = after
            .iter()
            .skip(1)
            .take_while(
                |item| !matches!(&item.event, Entry::ChildStarted(s) if s.call_id == start.call_id),
            )
            .find_map(|item| match &item.event {
                Entry::ChildSettled(end) if end.call_id == start.call_id => Some(end),
                _ => None,
            });
        let mut usage = WorkerUsage::default();
        let mut evidence = Vec::new();
        let mut model = None;
        let (mut ends, mut started) = (TaskEnds::default(), HashMap::new());
        // A continued child records each call in the next run.
        let round = Self::started(before)
            .filter(|(_, earlier)| earlier.child == start.child)
            .count() as u64;
        let run = worker.first().map(|item| item.run.0 + round);
        for (index, item) in worker.iter().enumerate() {
            if index > 0 && Some(item.run.0) != run {
                continue;
            }
            for (task, how) in ends.read(item) {
                if let Some(act) = started.remove(task) {
                    let act: &mut WorkerAct = &mut evidence[act];
                    act.how = how;
                }
            }
            match &item.event {
                Entry::Opened(opening) => model = Some(opening.model.clone()),
                Entry::Used(receipt) => usage.add(receipt),
                Entry::ToolResult { id, how, text, .. } | Entry::LateTool { id, how, text, .. } => {
                    if let Some((tool, args)) = called(&worker[..index], id) {
                        let mut how = *how;
                        // This answer only says that the command started.
                        if how == How::Done && tool == "shell" && task_detached(args) {
                            how = How::Unknown;
                            if let Some(task) = task_started(args, text) {
                                started.insert(task, evidence.len());
                            }
                        }
                        evidence.push(WorkerAct {
                            tool: tool.into(),
                            how,
                        });
                    }
                }
                _ => {}
            }
        }
        Self {
            spec: called(before, &start.call_id).and_then(|(_, args)| WorkerSpec::parse(args)),
            worker: start.child.clone(),
            grant: start.grant.clone(),
            how: end.map(|end| end.how),
            summary: end.map(|end| end.result.clone()).unwrap_or_default(),
            model,
            usage,
            evidence,
        }
    }
}
