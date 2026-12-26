// SPDX-License-Identifier: MIT
//! What a character is after over several days.
use super::{Entry, ledger::*};

pub(super) fn start(_life: &mut Life, _setting: &Setting) {}

pub(super) fn apply(_life: &mut Life, _before: &Life, _setting: &Setting, _entry: &Entry<'_>) {}

pub(super) fn today(_life: &Life, _agent: &str, _from: Ms, _until: Ms) -> Vec<Attempt> {
    vec![]
}

pub(super) fn unanswered(_life: &Life, _agent: &str) -> Vec<PlanId> {
    vec![]
}
