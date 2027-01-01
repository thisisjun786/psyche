// SPDX-License-Identifier: AGPL-3.0-only
//! Writes down what a send used if no engine step does so.
use super::Wall;
use psys_model::Clock;
use psys_outlets::{Owner, model::Wire, usage::Measurement};
use psys_runtime::drive::receipts::{Attempt, FileReceipts};
use std::sync::atomic::{AtomicU64, Ordering};

/// A name no other send of this product has, in this process or another.
pub(super) fn step(kind: &str) -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let next = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("{kind}/{}-{}-{next}", Wall.now().0, std::process::id())
}

/// The one receipt of a step, without the request, of which nothing is kept here.
/// `false` if an earlier look or another session wrote it before.
pub(crate) fn keep(
    receipts: &FileReceipts,
    owner: &Owner,
    (engine, step): (&str, String),
    used: Measurement,
) -> bool {
    let gone = Wire {
        bytes: vec![],
        plain: vec![],
        ends: vec![],
        marks: vec![],
        once: false,
    };
    let attempt = Attempt {
        engine: engine.into(),
        step,
        fence: 0,
        attempt: 1,
        receipt: used.receipt((1, 1), &gone, None, None),
    };
    receipts.append_once(owner, &attempt).unwrap_or_else(|_| {
        crate::report()(&format!("missing 1 usage receipt of {engine}"));
        true
    })
}
