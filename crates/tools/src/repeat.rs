// SPDX-License-Identifier: AGPL-3.0-only
//! Lines that the model has already seen. A file read twice, or a log that
//! repeats an earlier one, shows only what is new and names where the rest
//! stands. This compares texts on this computer and asks nobody.
use crate::output::{HEAD, LEAST_SAVED, TAIL, lines, tokens};
use psys_types::Repeat;
use std::{collections::HashMap, ops::Range};

/// An earlier result with the parts that the model still has before it.
pub struct Seen<'a> {
    pub seq: u64,
    pub text: &'a str,
    pub parts: &'a [Range<usize>],
}

/// A shorter run of equal lines is read faster than a reference to it.
const RUN: usize = 8;
/// Lines that stay at both ends of a run. They show where it joins the rest, so
/// that a line removed next to them is noticed.
const EDGE: usize = 2;
/// Places of one line that are followed. A line that stands everywhere, such as
/// a closing brace, finds its place through its neighbours.
const PLACES: usize = 32;
/// What the line in place of a run costs.
const MARK: usize = 60;

/// The runs of whole lines in `text` that stand word for word in one of the
/// `seen` results, in order and apart from each other. Empty if that would save
/// too little.
#[must_use]
pub fn find(text: &str, seen: &[Seen<'_>]) -> Vec<Repeat> {
    let own = lines(text);
    if own.len() < RUN + HEAD + TAIL {
        return Vec::new();
    }
    // Every visible part is a list of lines. A line cut by its edge is none.
    let mut parts: Vec<(u64, &str, Vec<Range<usize>>)> = Vec::new();
    for result in seen {
        let all = lines(result.text);
        for part in result.parts {
            let inside = |line: &&Range<usize>| part.start <= line.start && line.end <= part.end;
            let within: Vec<_> = all.iter().filter(inside).cloned().collect();
            if within.len() >= RUN {
                parts.push((result.seq, result.text, within));
            }
        }
    }
    let wanted: std::collections::HashSet<&str> =
        own.iter().map(|line| &text[line.clone()]).collect();
    let mut places: HashMap<&str, Vec<(usize, usize)>> = HashMap::new();
    // The newest place comes first.
    for (part, (_, other, within)) in parts.iter().enumerate().rev() {
        for (at, line) in within.iter().enumerate() {
            let line = &other[line.clone()];
            if line.trim().is_empty() || !wanted.contains(line) {
                continue;
            }
            let found = places.entry(line).or_default();
            if found.len() < PLACES {
                found.push((part, at));
            }
        }
    }
    let mut found = Vec::new();
    let mut at = HEAD.saturating_sub(EDGE);
    while at + RUN <= own.len() {
        let length = |&(part, from): &(usize, usize)| {
            let (_, other, within) = &parts[part];
            own[at..]
                .iter()
                .zip(&within[from..])
                .take_while(|(mine, its)| text[(*mine).clone()] == other[(*its).clone()])
                .count()
        };
        let best = places
            .get(&text[own[at].clone()])
            .into_iter()
            .flatten()
            .map(|place| (length(place), *place))
            // The first of equally long runs is the newest.
            .reduce(|best, next| if next.0 > best.0 { next } else { best });
        let Some((run, (part, from))) = best.filter(|(run, _)| *run >= RUN) else {
            at += 1;
            continue;
        };
        let first = (at + EDGE).max(HEAD);
        let last = (at + run - EDGE).min(own.len() - TAIL);
        if first < last {
            let range = own[first].start..own[last - 1].end;
            let (of, _, within) = &parts[part];
            if tokens(&text[range.clone()]) > MARK {
                found.push(Repeat {
                    range,
                    of: *of,
                    at: within[from + first - at].start,
                });
            }
        }
        at += run;
    }
    let saved = |repeat: &Repeat| tokens(&text[repeat.range.clone()]) - MARK;
    if found.iter().map(saved).sum::<usize>() < LEAST_SAVED {
        found.clear();
    }
    found
}

/// Take the repeated runs, and the line on either side of each, out of `gaps`.
/// Two gaps never touch, and each then says what it stands for.
pub(crate) fn beside(text: &str, gaps: Vec<Range<usize>>, repeats: &[Repeat]) -> Vec<Range<usize>> {
    if repeats.is_empty() {
        return gaps;
    }
    let around = repeats.iter().map(|repeat| {
        let before = text[..repeat.range.start].trim_end_matches('\n');
        let start = before.rfind('\n').map_or(0, |at| at + 1);
        let end = (text[repeat.range.end..].find('\n'))
            .map_or(text.len(), |at| repeat.range.end + at + 1);
        start..end
    });
    let mut around: Vec<_> = around.collect();
    psys_types::output::fit_gaps(text, &(0..text.len()), &mut around);
    gaps.iter()
        .flat_map(|gap| {
            let parts = psys_types::output::parts(gap, &around);
            parts.into_iter().filter(|part| part.start < part.end)
        })
        .collect()
}

#[cfg(test)]
#[path = "repeat/tests.rs"]
mod tests;
