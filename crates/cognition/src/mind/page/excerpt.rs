// SPDX-License-Identifier: AGPL-3.0-only
use super::{Claim, Kind, history};
use std::collections::{BTreeMap, VecDeque};

/// Select complete lines within a character budget including newlines.
/// Keep the original indices for `trace`. Gaps in indices mean omitted steps.
pub fn excerpt(page: &Claim, chars: usize) -> Vec<(usize, &str)> {
    if page.kind != Kind::Page {
        return Vec::new();
    }
    let lines: Vec<_> = page.text.lines().collect();
    let Some(last) = lines.len().checked_sub(1) else {
        return Vec::new();
    };
    let mut selected = BTreeMap::new();
    let mut left = chars;
    let mut take = |i| {
        let line: &str = lines[i];
        let cost = line.chars().count() + usize::from(!selected.is_empty());
        if cost <= left && !selected.contains_key(&i) {
            selected.insert(i, line);
            left -= cost;
            true
        } else {
            false
        }
    };
    // Reserve space for the present before the endpoints. The map restores
    // chronology even when a future plan follows the current state.
    let mut first = None;
    for (i, line) in lines.iter().enumerate() {
        let text = line.trim_start_matches("[fiction] ");
        let Some((role, rest)) = text.split_once(" — ") else {
            continue;
        };
        first.get_or_insert(i);
        if matches!(
            role,
            history::PRESENT | history::LATEST | history::LATEST_FACT
        ) || (role == "History"
            && (rest.starts_with("Current report — ") || rest.starts_with("Latest report — ")))
        {
            take(i);
            break;
        }
    }
    let first = first.unwrap_or(0);
    take(0);
    take(first);
    take(last);
    for i in 1..first {
        take(i);
    }
    // Bisect remaining spans breadth first so the middle of a long life
    // survives even when only a handful of steps fit.
    let mut spans = VecDeque::from([(first, last)]);
    while let Some((a, b)) = spans.pop_front() {
        if b <= a + 1 {
            continue;
        }
        let mid = a.midpoint(b);
        take(mid);
        spans.extend([(a, mid), (mid, b)]);
    }
    selected.into_iter().collect()
}
