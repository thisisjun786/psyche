// SPDX-License-Identifier: MIT
//! Why one character stands closer to or further from another, and what is unsettled.
use super::{Entry, ledger::*};
use serde_json::{Value, json};

pub(super) fn start(_life: &mut Life, _setting: &Setting) {}

pub(super) fn apply(_life: &mut Life, _before: &Life, _setting: &Setting, _entry: &Entry<'_>) {}

pub(super) fn admit(
    _life: &Life,
    _agent: &str,
    _others: &[AgentId],
    _shifts: Vec<Shift>,
    _matters: Vec<MatterMove>,
) -> (Vec<Shift>, Vec<MatterMove>) {
    (vec![], vec![])
}

pub(super) fn toward(_setting: &Setting, _life: &Life, _from: &str, _to: &str) -> Value {
    json!({})
}
