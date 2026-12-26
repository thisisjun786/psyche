// SPDX-License-Identifier: MIT
//! The timeline: posts, readers and comments.
use super::{Entry, ledger::*};

pub(super) fn apply(_life: &mut Life, _before: &Life, _setting: &Setting, _entry: &Entry<'_>) {}

pub(super) fn unread(_life: &Life, _agent: &str) -> Vec<Seq> {
    vec![]
}
