// SPDX-License-Identifier: MIT
//! The caller supplies standing rows known at the chosen knowledge time.
//! `at` selects when a relation held, independently of when it was learned.
use super::super::{
    claim::{Kind, Moment, Relation, Standing, Verdict, Why},
    ports::Kept,
};
use std::collections::{BTreeMap, BTreeSet};

type Links<'a> = BTreeMap<&'a str, Vec<&'a str>>;

/// Project standing verdicts onto a disposable search snapshot. `replaced_by`
/// alone cannot distinguish a correction from the end of a valid interval.
#[must_use]
pub fn with_verdicts(rows: &[Kept], verdicts: &[Verdict]) -> Vec<Kept> {
    let mut projected = rows.to_vec();
    let positions: BTreeMap<_, _> = rows
        .iter()
        .enumerate()
        .map(|(i, k)| (format!("record:{}", k.seq), i))
        .collect();
    let mut hidden = BTreeSet::new();
    for v in verdicts {
        if v.earlier.revision != 1 || v.later.revision != 1 {
            continue;
        }
        let (Some(&a), Some(&b)) = (positions.get(&v.earlier.id), positions.get(&v.later.id))
        else {
            continue;
        };
        if rows[a].claim.fiction != rows[b].claim.fiction {
            continue;
        }
        match v.standing {
            Standing::Replaces(Why::Changed | Why::Ended) => {
                if v.standing == Standing::Replaces(Why::Ended) {
                    hidden.insert(b);
                }
                if let Some(end) = v.boundary {
                    let old = &mut projected[a];
                    old.claim.held.to = Some(old.claim.held.to.map_or(end, |t| t.min(end)));
                    if old.replaced_by == Some(rows[b].seq) {
                        old.replaced_by = None;
                    }
                } else {
                    hidden.insert(a);
                }
            }
            Standing::Replaces(Why::Corrected | Why::Reread) => {
                hidden.insert(a);
            }
            Standing::Undecided => {
                hidden.extend([a, b]);
            }
            Standing::Repeats | Standing::Together => {}
        }
    }
    projected
        .into_iter()
        .enumerate()
        .filter_map(|(i, k)| (!hidden.contains(&i)).then_some(k))
        .collect()
}

fn reachable<'a>(links: &Links<'a>, seed: &'a str) -> BTreeSet<&'a str> {
    let mut seen = BTreeSet::new();
    let mut pending = vec![seed];
    while let Some(name) = pending.pop() {
        if seen.insert(name)
            && let Some(next) = links.get(name)
        {
            pending.extend(next.iter().copied());
        }
    }
    seen
}

fn holds(row: &Kept, successors: &[&Kept], at: Option<Moment>) -> bool {
    let claim = &row.claim;
    if !row.undecided.is_empty() || claim.replaces.as_ref().is_some_and(|r| r.why == Why::Ended) {
        return false;
    }
    let mut span = claim.held;
    let mut accounted = row.replaced_by.is_none();
    for next in successors {
        if next.claim.fiction != claim.fiction
            || next.claim.kind != claim.kind
            || next.claim.holder != claim.holder
        {
            continue;
        }
        accounted |= row.replaced_by == Some(next.seq);
        match next.claim.replaces.as_ref().map(|r| r.why) {
            Some(Why::Changed | Why::Ended) => {
                let Some(end) = next.claim.held.from else {
                    return false;
                };
                span.to = Some(span.to.map_or(end, |to| to.min(end)));
            }
            Some(Why::Corrected | Why::Reread) | None => return false,
        }
    }
    if let (Some(from), Some(to)) = (span.from, span.to)
        && from >= to
    {
        return false;
    }
    accounted
        && at.is_none_or(|t| {
            span.from.is_none_or(|from| from <= t) && span.to.is_none_or(|to| t < to)
        })
}

struct Graph<'a> {
    aliases: Links<'a>,
    kinds: Vec<(&'a str, &'a str)>,
}

enum Direction {
    Above,
    Below,
}

impl<'a> Graph<'a> {
    fn new(rows: &'a [Kept], holder: &str, at: Option<Moment>, fiction: bool) -> Self {
        let visible = |row: &&Kept| {
            (row.claim.fiction == fiction
                || (row.claim.holder.is_empty()
                    && !row.claim.fiction
                    && row.claim.kind == Kind::Fact
                    && row
                        .claim
                        .relation
                        .as_ref()
                        .is_some_and(|r| r.predicate == "kind_of")))
                && (row.claim.kind != Kind::Reading || row.claim.holder == holder)
        };
        let mut successors = BTreeMap::<&str, Vec<&Kept>>::new();
        for row in rows.iter().filter(visible) {
            if let Some(link) = &row.claim.replaces
                && link.claim.revision == 1
            {
                successors.entry(&link.claim.id).or_default().push(row);
            }
        }
        let mut aliases = Links::new();
        let mut kinds = Vec::new();
        let mut distinct = Vec::new();
        for row in rows.iter().filter(visible) {
            let claim = &row.claim;
            let Some(edge) = &claim.relation else {
                continue;
            };
            let next = successors
                .get(format!("record:{}", row.seq).as_str())
                .map_or(&[][..], Vec::as_slice);
            if !holds(row, next, at) {
                continue;
            }
            let (a, b) = (edge.subject.as_str(), edge.object.as_str());
            match edge.predicate.as_str() {
                "same_as" => {
                    aliases.entry(a).or_default().push(b);
                    aliases.entry(b).or_default().push(a);
                }
                "not_same_as" => distinct.push((a, b)),
                "kind_of" if claim.holder.is_empty() || claim.holder == holder => {
                    kinds.push((a, b))
                }
                _ => {}
            }
        }
        // No evidence chooses which link in a contradictory chain to discard.
        // Across all times a denial can be disjoint from a possible cycle.
        if at.is_some() {
            for (a, b) in distinct {
                let component = reachable(&aliases, a);
                if component.contains(b) {
                    for name in component {
                        aliases.remove(name);
                    }
                }
            }
        }
        Self { aliases, kinds }
    }

    fn hierarchy(mut self, direction: Direction) -> Links<'a> {
        for (child, parent) in self.kinds {
            let (from, to) = match direction {
                Direction::Above => (child, parent),
                Direction::Below => (parent, child),
            };
            self.aliases.entry(from).or_default().push(to);
        }
        self.aliases
    }

    fn relatives(self, name: &'a str, direction: Direction) -> BTreeSet<String> {
        let seeds = reachable(&self.aliases, name);
        reachable(&self.hierarchy(direction), name)
            .difference(&seeds)
            .map(|s| (*s).to_owned())
            .collect()
    }
}

/// All uncontradicted names for the seed, including the seed itself.
#[must_use]
pub fn names(rows: &[Kept], name: &str, holder: &str, at: Moment) -> BTreeSet<String> {
    reachable(&Graph::new(rows, holder, Some(at), false).aliases, name)
        .into_iter()
        .map(str::to_owned)
        .collect()
}

/// Strict ancestors and their aliases, excluding all names of the seed.
#[must_use]
pub fn above(rows: &[Kept], name: &str, holder: &str, at: Moment) -> BTreeSet<String> {
    Graph::new(rows, holder, Some(at), false).relatives(name, Direction::Above)
}

/// Strict descendants and their aliases, excluding all names of the seed.
#[must_use]
pub fn below(rows: &[Kept], name: &str, holder: &str, at: Moment) -> BTreeSet<String> {
    Graph::new(rows, holder, Some(at), false).relatives(name, Direction::Below)
}

/// Reject a possible hierarchy cycle even when its links held at different times.
pub(super) fn would_cycle_in(rows: &[Kept], edge: &Relation, holder: &str, fiction: bool) -> bool {
    let (a, b) = (edge.subject.as_str(), edge.object.as_str());
    let graph = Graph::new(rows, holder, None, fiction);
    match edge.predicate.as_str() {
        "kind_of" => reachable(&graph.hierarchy(Direction::Above), b).contains(a),
        "same_as" => {
            // Merging an ancestor with its descendant collapses a strict path.
            if reachable(&graph.aliases, a).contains(b) {
                return false;
            }
            let up = graph.hierarchy(Direction::Above);
            reachable(&up, a).contains(b) || reachable(&up, b).contains(a)
        }
        _ => false,
    }
}

#[cfg(test)]
#[path = "graph_tests.rs"]
mod tests;
