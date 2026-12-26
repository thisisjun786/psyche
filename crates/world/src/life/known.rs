// SPDX-License-Identifier: MIT
//! What each character knows, how, and since when.
use super::{Entry, ledger::*};
use serde_json::{Value, json};

pub(super) fn apply(_life: &mut Life, _before: &Life, _setting: &Setting, _entry: &Entry<'_>) {}

pub(super) fn brief(_setting: &Setting, _life: &Life, _agent: &str) -> Value {
    json!([])
}

pub(super) fn knows(_life: &Life, _agent: &str, _seq: Seq) -> bool {
    false
}
