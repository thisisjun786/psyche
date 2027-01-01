// SPDX-License-Identifier: AGPL-3.0-only
//! Writes down what a send used if no engine step does so.
use super::Wall;
use psys_model::Clock;
use psys_outlets::{
    Owner,
    model::{Format, Wire},
    receipt::{Outcome, Receipts},
    usage::Measurement,
};
use psys_runtime::drive::receipts::{Attempt, FileReceipts, Outlet};
use psys_types::At;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

/// A name no other send of this product has, in this process or another.
pub(super) fn step(kind: &str) -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let next = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("{kind}/{}-{}-{next}", Wall.now().0, std::process::id())
}

/// One receipt without its request, of which nothing is kept here.
pub(crate) fn keep(
    receipts: &FileReceipts,
    owner: &Owner,
    (engine, step): (&str, String),
    used: Measurement,
) {
    let gone = Wire {
        bytes: vec![],
        plain: vec![],
        ends: vec![],
        marks: vec![],
    };
    let attempt = Attempt {
        engine: engine.into(),
        step,
        fence: 0,
        attempt: 1,
        receipt: used.receipt((1, 1), &gone, None, None),
    };
    if receipts.append(owner, &attempt).is_err() {
        crate::report()(&format!("missing 1 usage receipt of {engine}"));
    }
}

/// Keeps every send of a judge that has a service of its own.
pub(super) fn judgments(receipts: Arc<FileReceipts>, owner: Owner) -> Receipts {
    Arc::new(move |sent| {
        let used = Measurement {
            rejected: sent.outcome == Outcome::Refused,
            model: sent.requested_model.clone(),
            format: Format::Responses,
            sent: At(sent.sent_ms),
            first_piece: None,
            ended: At(sent.ended_ms),
            usage: sent.usage(),
            cost_usd: sent.cost_usd,
            retry_reason: None,
        };
        keep(&receipts, &owner, ("pieria", step("judgment")), used);
    })
}
