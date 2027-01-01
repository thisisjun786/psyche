// SPDX-License-Identifier: AGPL-3.0-only
#![forbid(unsafe_code)]
#![doc = include_str!("../README.md")]

mod book;
mod evidence;
mod ledger;
mod plan;
mod slice;

pub use book::{Book, BookError, ENGINE, KIND};
pub use evidence::{Ending, Fault, Handed, Outcome, Reports, Slot, Why, digest};
pub use ledger::{
    Assignment, Blocker, CardView, Event, Halt, Input, Ledger, Refusal, Standing, State,
};
pub use plan::{Card, Plan, PlanError, Step};
pub use psys_outlets::envelope::{
    Act, Ask, Criterion, Envelope, EvidenceChecker, Finding, Method, Place, Proof, Reach, Route,
    Target, Verdict, Wider,
};
pub use psys_types::Door;
pub use slice::{MAX_SKILLS, Page, Slice, TooManySkills};
