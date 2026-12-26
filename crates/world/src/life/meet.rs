// SPDX-License-Identifier: MIT
//! An exchange between two characters, spoken turn by turn or told in one step.
use super::{Entry, ledger::*};

pub(super) fn apply(_life: &mut Life, _before: &Life, _setting: &Setting, _entry: &Entry<'_>) {}

pub(super) fn due(_setting: &Setting, _life: &Life) -> Option<Due> {
    None
}
