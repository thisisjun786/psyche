// SPDX-License-Identifier: AGPL-3.0-only
//! Public conformance checks for a plug with a known input and expected answer.
//! Run `plug_test::check::<Heard>(Box::new(plug), input, expected).await`
//! in a Tokio test with time enabled. Use a fresh fixture for each case.
//! `psyche_outlets::plug_test::broken` checks more and needs neither this crate nor Tokio.

use super::{Clock, Reason, Slot, SystemClock, call};
pub use psyche_outlets::outlets::Answer;
use psyche_outlets::{Cancel, outlets::*};
use std::sync::Arc;

/// Check identity, cancellation before entry, deadline and size enforcement,
/// standing objections and the exact answer, including note visibility and sources.
pub async fn check<O: Outlet>(plug: Box<dyn Plug<O>>, input: O::In, expected: O::Out)
where
    O::Out: Answer,
{
    let slot = Slot::new(plug).expect("invalid plug identity");
    let clock: Arc<dyn Clock> = Arc::new(SystemClock::default());
    let slots = [slot];
    let cancelled = Cancel::default();
    cancelled.cancel();
    let input = Arc::new(input);
    let stopped = call::dispatch(&slots, input.clone(), &cancelled, &clock).await;
    assert!(stopped.value.is_empty());
    assert_eq!(stopped.failures.len(), 1);
    assert_eq!(stopped.failures[0].reason, Reason::Cancelled);
    let report = call::dispatch(&slots, input, &Cancel::default(), &clock).await;
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    let slot = &slots[0];
    assert_eq!(
        slot.check_name().expect("cannot recheck plug identity"),
        slot.name
    );
    assert_eq!(report.value, [(slot.name.clone(), expected)]);
    assert!(
        report.value[0].1.keeps_floor(),
        "an objection that stands is not weakened"
    );
}
