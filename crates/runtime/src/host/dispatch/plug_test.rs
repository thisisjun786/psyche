// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Public conformance checks for a plug with a known input and expected answer.
//! Run `plug_test::check::<Heard>(Box::new(plug), input, expected).await`
//! in a Tokio test with time enabled. Use a fresh fixture for each case.

use super::{Clock, Reason, Slot, SystemClock, call};
use psyche_outlets::{Cancel, model::Instructions, outlets::*};
use std::{fmt::Debug, sync::Arc};

/// The text budget applies to a plug's entire contribution, in Unicode scalars.
pub trait Answer: Send + Eq + Debug + 'static {
    fn chars(&self) -> usize;
}

impl Answer for Instructions {
    fn chars(&self) -> usize {
        self.fixed.chars().count() + self.session.chars().count()
    }
}

impl Answer for Vec<Note> {
    fn chars(&self) -> usize {
        self.iter().map(|note| note.text.chars().count()).sum()
    }
}

impl Answer for Narrow {
    fn chars(&self) -> usize {
        match self {
            Self::NoObjection => 0,
            Self::Ask(text) | Self::Deny(text) => text.chars().count(),
        }
    }
}

impl Answer for Look {
    fn chars(&self) -> usize {
        0
    }
}

impl Answer for () {
    fn chars(&self) -> usize {
        0
    }
}

/// Check identity, cancellation before entry, deadline and size enforcement,
/// and exact answer (including visibility and source revisions for notes).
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
}
