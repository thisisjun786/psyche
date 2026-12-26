// SPDX-License-Identifier: MIT
//! The timeline: posts, readers and comments.
use super::{
    Entry,
    ledger::{Life, Setting},
};

pub(super) fn apply(_life: &mut Life, _before: &Life, _setting: &Setting, _entry: &Entry<'_>) {}
