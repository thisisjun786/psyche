// SPDX-License-Identifier: MIT
//! Where an attempt ends up. Code decides time, place and presence.
use super::{
    Entry,
    ledger::{Life, Setting},
};

pub(super) fn apply(_life: &mut Life, _before: &Life, _setting: &Setting, _entry: &Entry<'_>) {}
