// SPDX-License-Identifier: MIT
use super::sequence;
use crate::mind::{
    claim::{Moment, Standing, Verdict},
    ports::Kept,
};
use std::collections::BTreeMap;

// Kept describes the present. Remove links added by explicit verdicts,
// preserve inline versions and replay only the verdicts known at the cutoff.
pub(super) fn as_of(rows: &mut [Kept], verdicts: &[(u64, Verdict)], cutoff: Moment) {
    let mut index: BTreeMap<_, _> = rows.iter_mut().map(|row| (row.seq, row)).collect();
    for row in index.values_mut() {
        row.undecided.clear();
        row.repeats.clear();
    }
    for (_, v) in verdicts {
        if matches!(v.standing, Standing::Replaces(_))
            && let Some(id) = sequence(&v.earlier)
            && let Some(old) = index.get_mut(&id)
            && old.replaced_by == sequence(&v.later)
        {
            old.replaced_by = None;
        }
    }
    for (_, v) in verdicts {
        if v.learned_at > cutoff {
            continue;
        }
        let (Some(a), Some(b)) = (sequence(&v.earlier), sequence(&v.later)) else {
            continue;
        };
        for (id, peer) in [(a, b), (b, a)] {
            let Some(row) = index.get_mut(&id) else {
                continue;
            };
            match v.standing {
                Standing::Undecided => row.undecided.push(peer),
                Standing::Repeats => row.repeats.push(peer),
                Standing::Replaces(_) if id == a => {
                    row.replaced_by = Some(row.replaced_by.map_or(b, |next| next.min(b)))
                }
                Standing::Replaces(_) | Standing::Together => {}
            }
        }
    }
}
