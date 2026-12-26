// SPDX-License-Identifier: MIT
//! Which step comes next, and what a gap closes.
use super::{
    Entry,
    ledger::{Life, Setting},
};

pub(super) fn apply(_life: &mut Life, _before: &Life, _setting: &Setting, _entry: &Entry<'_>) {}
