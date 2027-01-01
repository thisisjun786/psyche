// SPDX-License-Identifier: AGPL-3.0-only
#![forbid(unsafe_code)]
#![doc = include_str!("../README.md")]

mod book;
pub mod design_map;
mod evidence;
mod ledger;
mod plan;
mod slice;

pub use book::{Book, BookError, ENGINE, Hold, KIND};
pub use evidence::{Ending, Fault, Outcome, Reports, Why};
pub use ledger::{
    Assignment, Blocker, CardView, Event, Halt, Input, Ledger, Refusal, Standing, State,
};
pub use plan::{Plan, PlanError};
pub use psys_outlets::envelope::{
    Act, Ask, Card, Criterion, Envelope, EvidenceChecker, Finding, Handed, Method, Place, Proof,
    Reach, Route, Slot, Step, Target, Verdict, Wider, digest,
};
pub use psys_types::Door;
pub use slice::{MAX_SKILLS, Page, Slice, TooManySkills};
