// SPDX-License-Identifier: MIT
//! Which step comes next, and what a gap closes.
use super::{Entry, ledger::*};

pub(super) fn apply(_life: &mut Life, _before: &Life, _setting: &Setting, _entry: &Entry<'_>) {}

pub(super) fn next(
    _setting: &Setting,
    _life: &Life,
    _meeting: Option<Due>,
    _outside: &[Outside],
    _now: Ms,
) -> Option<Due> {
    None
}

pub(super) fn wake_at(
    _setting: &Setting,
    _life: &Life,
    _meeting: Option<&Due>,
    _outside: &[Outside],
    _now: Ms,
) -> Option<Ms> {
    None
}

pub(super) fn instant(life: &Life, _due: &Due) -> Ms {
    life.now
}
