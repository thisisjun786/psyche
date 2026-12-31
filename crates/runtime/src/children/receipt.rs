// SPDX-License-Identifier: AGPL-3.0-only
//! What one worker did, read from the two journals that already record it.
//! Nothing here is stored again, so a receipt cannot disagree with them.
use super::{WorkerSpec, script::CODE_TOOL};
use psys_types::{
    Block, ChildGrant, ChildHow, ChildStarted, Entry, How, Item, Receipt, SessionKey,
};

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
    items.iter().rev().find_map(|item| {
        let Entry::Answer { answer, .. } = &item.event else {
            return None;
        };
        answer.blocks.iter().find_map(|block| match block {
            Block::Call {
                id: call,
                tool,
                args,
                ..
            } if call == id => Some((tool.as_str(), args.0.as_str())),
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

impl WorkerReceipt {
    /// The workers this session started, in start order. A program that called
    /// tools is not one of them.
    pub fn started(parent: &[Item]) -> impl Iterator<Item = &ChildStarted> {
        parent.iter().filter_map(|item| match &item.event {
            Entry::ChildStarted(start) if !runs_code(parent, start) => Some(start),
            _ => None,
        })
    }

    /// `worker` holds the entries of the session named by `start.child`. It is
    /// empty if the parent stopped before that session opened.
    pub fn read(parent: &[Item], start: &ChildStarted, worker: &[Item]) -> Self {
        // A later answer may reuse a settled call ID with another child.
        let at = parent
            .iter()
            .position(|item| matches!(&item.event, Entry::ChildStarted(s) if s == start))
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
        for (index, item) in worker.iter().enumerate() {
            match &item.event {
                Entry::Opened(opening) => model = Some(opening.model.clone()),
                Entry::Used(receipt) => usage.add(receipt),
                Entry::ToolResult { id, how, .. } | Entry::LateTool { id, how, .. } => {
                    if let Some((tool, _)) = called(&worker[..index], id) {
                        evidence.push(WorkerAct {
                            tool: tool.into(),
                            how: *how,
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
