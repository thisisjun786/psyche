// SPDX-License-Identifier: AGPL-3.0-only
//! Durable inputs to the run reducer, distinct from provider responses.
use crate::{Delivery, Entry, Item, Kind, MessageId, RunId};
use alloc::vec::Vec;

/// `Not` requires proof the request cannot arrive later.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Found {
    Happened,
    Not,
    CannotTell,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ModelError {
    TooLong,
    Later,
    MalformedStream,
    LocalPolicyBlock,
    Fatal,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum Event {
    Go,
    Ready {
        attempt: u64,
    },
    Called {
        attempt: u64,
        kinds: Vec<Kind>,
    },
    /// A truncated answer is never eligible for tool execution.
    CutOff {
        attempt: u64,
        kinds: Vec<Kind>,
    },
    Answered {
        attempt: u64,
    },
    Failed {
        attempt: u64,
        error: ModelError,
    },
    Compacted {
        attempt: u64,
        success: bool,
    },
    Wake {
        attempt: u64,
    },
    Allowed {
        id: u64,
        rev: u64,
    },
    /// Allows a child that the model works alongside instead of waiting for.
    Background {
        id: u64,
        rev: u64,
    },
    /// A recoverable refusal. Remember its origin across a restart.
    PolicyDenied {
        id: u64,
        rev: u64,
    },
    PolicyBlocked {
        id: u64,
        rev: u64,
    },
    Denied {
        id: u64,
        rev: u64,
    },
    Ask {
        id: u64,
        rev: u64,
    },
    Unsure {
        id: u64,
        rev: u64,
    },
    Result {
        id: u64,
    },
    ChildDone {
        id: u64,
    },
    Yes {
        id: u64,
        rev: u64,
    },
    No {
        id: u64,
        rev: u64,
    },
    Said {
        id: MessageId,
        delivery: Delivery,
    },
    Stop,
    Gone {
        /// Number of the cut whose worker set was checked.
        cut: u64,
        sure: bool,
    },
    PowerOn,
    Checked {
        id: u64,
        found: Found,
    },
}

/// Select one run's inputs from validated session items in journal order.
pub fn for_run(run: RunId, items: &[Item]) -> impl Iterator<Item = Event> + '_ {
    // The arrival itself is sufficient even if the host died before it could
    // dispatch Said. An explicit copy of the same input must not replay twice.
    let mut arrivals = alloc::collections::BTreeSet::new();
    items.iter().filter_map(move |item| match &item.event {
        Entry::Words(m) if item.run == run => {
            arrivals.insert(m.id);
            Some(Event::Said {
                id: m.id,
                delivery: m.delivery,
            })
        }
        Entry::Loop(Event::Said { id, .. }) if arrivals.contains(id) => None,
        Entry::Loop(event) if item.run == run => Some(event.clone()),
        _ => None,
    })
}
