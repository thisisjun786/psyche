// SPDX-License-Identifier: AGPL-3.0-only
//! What a parent sees of its children. With the feature `tools`, also bind each child
//! to a private worker.
#[cfg(feature = "tools")]
mod bind;

#[cfg(feature = "tools")]
pub use bind::{copying, factory, in_copy};
use psys_outlets::BoxFuture;
use psys_outlets::media::Reads;
use psys_outlets::model::{
    Affinity, Answering, Block, Diagnostic, Model, ModelError, Receipt, Request, Wire,
};
use psys_outlets::store::StoreError;
/// The worker contract any core shares: the request, its modes and the result.
pub use psys_runtime::{
    ChildConnection, ChildConnections, ChildModel, WorkerAct, WorkerMode, WorkerModel,
    WorkerReceipt, WorkerSpec, WorkerUsage,
};
use psys_session_journal::Sessions;
use psys_types::{Cancel, SessionKey};
use std::sync::Arc;

/// Every worker this session started, in start order, with its summary, usage
/// and tool results. Reading takes no writer, so it also works while they run.
/// Pass `worker.name` to `Live::stop_child` to stop one of them.
///
/// # Errors
///
/// Fails if the parent's journal or a worker's existing journal is unreadable.
pub fn receipts(db: &Sessions, parent: &SessionKey) -> Result<Vec<WorkerReceipt>, StoreError> {
    let items = db.entries(parent)?.items;
    let known: std::collections::HashSet<_> = db.keys(&parent.owner)?.into_iter().collect();
    WorkerReceipt::started(&items)
        .map(|(seq, start)| {
            // A parent can stop before the worker's own session opens.
            let worker = if known.contains(&start.child) {
                db.entries(&start.child)?.items
            } else {
                Vec::new()
            };
            Ok(WorkerReceipt::read(&items, (seq, start), &worker))
        })
        .collect()
}

/// The runtime records a generic refusal. Explain the next step to the
/// child on every replay, leaving the recorded outcome and parent intact.
pub struct ChildGuidance<M> {
    pub gateway: Arc<M>,
    pub parent: SessionKey,
}

const DENIED: &str = "Permission denied.";

fn denied(block: &Block) -> bool {
    matches!(block, Block::Result { error: true, text, .. } if text == DENIED)
}

/// What a delegated task reads in place of a plain refusal.
pub fn guide(request: &mut Request) {
    let blocks = request.messages.iter_mut().flat_map(|m| &mut m.blocks);
    for block in blocks.filter(|block| denied(block)) {
        if let Block::Result { text, .. } = block {
            guide_result(text);
        }
    }
}

/// The same for the words of one failed result. Others stay as they are.
pub fn guide_result(text: &mut String) {
    if text == DENIED {
        text.push_str(" The parent must perform this action. Report it to the parent.");
    }
}

impl<M: Model> Model for ChildGuidance<M> {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        self.wire_after(request, None)
    }

    fn wire_after(&self, request: &Request, prior: Option<&Receipt>) -> Result<Wire, ModelError> {
        if !matches!(&request.affinity, Affinity::Session(key) if key != &self.parent) {
            return self.gateway.wire_after(request, prior);
        }
        let blocks = request.messages.iter().flat_map(|message| &message.blocks);
        if !blocks.into_iter().any(denied) {
            return self.gateway.wire_after(request, prior);
        }
        let mut child = request.clone();
        guide(&mut child);
        self.gateway.wire_after(&child, prior)
    }

    fn reads(&self, model: &str) -> Reads {
        self.gateway.reads(model)
    }

    fn diagnostic(&self, error: &ModelError) -> Option<Diagnostic> {
        self.gateway.diagnostic(error)
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        self.gateway.send(wire, cancel)
    }
}
