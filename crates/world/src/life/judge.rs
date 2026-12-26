// SPDX-License-Identifier: MIT
//! Where an attempt ends up. Code decides time, place and presence.
use super::{Entry, ledger::*};

pub(super) fn apply(_life: &mut Life, _before: &Life, _setting: &Setting, _entry: &Entry<'_>) {}

pub(super) fn tick(_setting: &Setting, _life: &Life, at: Ms) -> Tick {
    Tick {
        at,
        verdicts: vec![],
        sights: vec![],
        encounters: vec![],
    }
}
